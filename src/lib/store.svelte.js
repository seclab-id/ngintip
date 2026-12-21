import { listen } from '@tauri-apps/api/event';
import { open, save } from '@tauri-apps/plugin-dialog';
import * as api from './api.js';
import { DEFAULT_COLUMN_KEYS, normalizeColumns } from './columns.js';
import { emptyAdvanced, advActive, newFilter, isWebSocket, BASIC_EXCLUDE_FILTERS } from './histfilter.js';
import { emptyHide } from './hidefilter.js';
import { scanFlow, compileRules, ruleError, SEVERITY_ORDER, flowInScope, DEFAULT_PASSIVE_SCOPE } from './passive.js';
import { inScope } from './scope.js';
import { BUILTIN_RULES } from './passive-rules.js';
import { toCurl } from './curl.js';
import { generate, MAX_REQUESTS, defaultPayloadConfig, clearPositions, pacer } from './intruder.js';
import { followRequest, redirectInfo } from './redirect.js';
import { BRAND, brandKey } from './brand.js';
import { newInterceptRule, normalizeInterceptRule } from './interceptfilter.js';
import { prettyBody, stripTruncation } from './message.js';
import { normalizeEntry, templateFields, newField, kindInfo, cloneFields } from './vault.js';
import { dirOf } from './projectName.js';
import { renderPng } from './flowimage.js';
import { SAVED_COLUMNS } from './organizer.js';
import { isHandshakeRequest, isSocketUrl, requestPath, socketAddress } from './wsframe.js';
import { proxyReachable, proxyUrl, strandedMessage, whyNoListener } from './net.js';

// Extension scope surfaces (must match Rust's Surface tokens), in canonical order.
export const EXT_SURFACES = ['proxy', 'interceptor', 'repeater', 'intruder'];
/** Parse an extension scope string into the set of surfaces it covers. Empty, "all"
 *  and the legacy "both" all mean every surface. */
export function extScopeSet(scope) {
  const s = String(scope ?? '').trim().toLowerCase();
  if (s === '' || s === 'all' || s === 'both') return new Set(EXT_SURFACES);
  return new Set(s.split(/[\s,|+]+/).filter(Boolean));
}
/** Where an extension's code actually comes from, for the consent prompt.
 *
 *  The two cases worth naming are the ones with no file on this machine: those run from
 *  the copy embedded in the project (`ExtensionSpec.body`), which is exactly how an
 *  extension arrives inside a project somebody else made. A path under your own home is
 *  a script you imported yourself. */
export function extensionOrigin(ext) {
  const path = String(ext?.path ?? '').trim();
  if (!path) return 'no file on this machine; it runs from the copy inside the project';
  if (ext?.missing) return `${path} (gone; it runs from the copy inside the project)`;
  return path;
}

/** True for exactly those two cases: the code only exists inside the project file.
 *
 *  `extensionOrigin` spells that out in a sentence; this is the same test as a flag, for
 *  the chip and the tint that let the consent prompt be read at a glance rather than
 *  line by line. The two must agree, which is pinned by a test. */
export function extensionCameWithProject(ext) {
  return !String(ext?.path ?? '').trim() || !!ext?.missing;
}

/** Serialize a surface set back to a scope string ("all" when every surface is on). */
export function extScopeString(set) {
  const on = EXT_SURFACES.filter((x) => set.has(x));
  return on.length === EXT_SURFACES.length ? 'all' : on.join(',');
}

// Repeater tabs live in the project file (settings table) under this key.
function loadTheme() {
  try {
    return localStorage.getItem(brandKey('theme')) || 'system';
  } catch {
    return 'system';
  }
}

// Opened-flow detail cache ceiling, persisted per machine (a UI memory/latency knob).
function loadDetailCacheMax() {
  try {
    const n = Number(localStorage.getItem(brandKey('detailCache')));
    return Number.isFinite(n) && n >= 5 ? Math.round(n) : DETAIL_CACHE_MAX;
  } catch {
    return DETAIL_CACHE_MAX;
  }
}

// Resolve 'system' to the live OS preference, so the stylesheet only needs ONE light
// block (:root[data-theme='light']) instead of duplicating it in a prefers-color-scheme
// media query. The result is always written to <html data-theme>.
function resolveTheme(theme) {
  if (theme !== 'system') return theme;
  try {
    return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
  } catch {
    return 'dark';
  }
}

function applyTheme(theme) {
  if (typeof document === 'undefined') return;
  document.documentElement.setAttribute('data-theme', resolveTheme(theme));
}

// Follow the OS appearance live while the user is on 'system'.
if (typeof window !== 'undefined' && window.matchMedia) {
  try {
    window.matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => {
      if (loadTheme() === 'system') applyTheme('system');
    });
  } catch {
    /* older webviews: ignore */
  }
}

const REPEATER_SETTING = 'repeater';
const INTRUDER_SETTING = 'intruder';
const HISTORY_COLUMNS_SETTING = 'historyColumns';
const HISTORY_SORT_SETTING = 'historySort';
const HISTORY_HIDE_SETTING = 'historyHide';
// "In scope only" checkbox + the advanced (structured) History filter, per project.
const HISTORY_FILTER_SETTING = 'historyFilter';
// Auto-save config (enabled + interval seconds), per project.
const AUTOSAVE_SETTING = 'autoSave';
// Prefix the backend puts on a save it refused because the document changed on disk
// (commands.rs STALE_DOC). Saving anyway is a decision for the user, not a retry.
const STALE_DOC = 'DOCUMENT_CHANGED';
const saveError = (e) => String(e).replace(new RegExp(`^(Error: )?${STALE_DOC}: `), '');
// Passive-scan config, per project: custom rules and which built-ins are off.
// Matches commands::SCOPE_KEY, the key the backend emits on a setting event.
const SCOPE_SETTING = 'scope';
const PASSIVE_RULES_SETTING = 'passiveRules';
const PASSIVE_DISABLED_SETTING = 'passiveDisabled';
const PASSIVE_FINDINGS_SETTING = 'passiveFindings';
const PASSIVE_SCANNED_SETTING = 'passiveScanned';
const PASSIVE_SCOPE_SETTING = 'passiveScope';
const PASSIVE_INSCOPE_SETTING = 'passiveInScope';
const PASSIVE_COLLAPSED_SETTING = 'passiveCollapsed';
const INTERCEPT_FILTER_SETTING = 'interceptFilter';
// Chrome DevTools Protocol for the launched browser, saved per project (default off).
const BROWSER_CDP_SETTING = 'browserCdp';
// Per-project MCP switch ({ enabled }). Absent = off, so a new project starts with MCP off.
const MCP_SETTING = 'mcp';
// Persistent browser profiles (cookies/history next to the project) + multi-profile list.
const BROWSER_PROFILES_SETTING = 'browserProfiles';
// Organizer: collections of saved requests, per project.
const ORGANIZER_SETTING = 'organizer';
// How much of a socket a saved Organizer record carries. A live socket can hold
// hundreds of thousands of frames and one frame can be megabytes, so both axes are
// capped: the record is evidence of what the socket did, not a second copy of the
// project. Frames are kept oldest first, and the record remembers the real total.
// Mirrors src-tauri/src/organizer.rs, so a record saved from the window and one saved
// by an agent mean the same thing. Three limits, whichever runs out first.
const WS_SAVE_FRAMES = 2000;
const WS_SAVE_TEXT = 16 * 1024;
const WS_SAVE_BYTES = 2 * 1024 * 1024;
// Organizer > Notes, kept under their own key so typing a note never rewrites the
// (possibly large) saved request/response bodies.
const ORGANIZER_NOTES_SETTING = 'organizerNotes';
// Organizer > saved-requests table sort, per project. Kept here rather than in the
// view so leaving the Organizer and coming back does not throw the order away.
const ORGANIZER_SORT_SETTING = 'organizerSort';
// Vault: credentials stored (plaintext) with the project; its UI lives in Settings.
const VAULT_SETTING = 'vault';
// Where tabs were kept before they moved into the project (webview-wide).
const LEGACY_REPEATER_KEY = 'intip.repeater';

// Suffix for ids made in the UI (Organizer notes, Vault entries and fields).
let organizerSeq = 0;

function makeTab(id, fields = {}) {
  return {
    id,
    name: String(id),
    group: '',
    target: 'https://example.com',
    raw: DEFAULT_RAW,
    note: '',
    response: null,
    sending: false,
    error: null,
    // Sent requests of this tab (oldest first, from the project file), the one
    // shown (index, or null while editing freely) and unsent edits set aside
    // while browsing the history.
    history: [],
    historyLoaded: false,
    pos: null,
    draft: null,
    loadingEntry: false,
    // Raw mode: skip extensions entirely for this tab's sends, so the request leaves
    // exactly as typed and the response is shown exactly as it arrived. Per tab and
    // per session: deliberately not persisted, so a forgotten bypass cannot outlive
    // the app and silently change what you send next time.
    rawMode: false,
    // A socket tab ('ws') replaces the request editor with a frame sender. Only `url`
    // and `payload` are worth keeping with the project: a connection is not a thing you
    // can save and reopen, so `connId`/`flowId` live for the session only.
    kind: 'http',
    url: '',
    payload: '',
    frameKind: 'text',
    connId: null,
    flowId: null,
    handshake: '',
    // How the toolbar describes the socket: idle -> connecting -> open -> closed.
    // `connId` alone cannot say it, because "never connected" and "the server hung up"
    // are both a missing connection and the operator needs to be told which one it is.
    wsState: 'idle',
    closedBy: '',
    closeCode: 1000,
    ...fields,
  };
}

/** A still-default, untouched Repeater tab: its request is the default, nothing was
 *  sent from it and it was not renamed/grouped/noted. Safe to fill in place when the
 *  first real request arrives, instead of leaving a blank tab beside it. */
/** An Intruder tab still exactly as `makeIntruderTab` left it: nothing to lose by reusing it. */
function isPristineIntruderTab(t) {
  return (
    !!t &&
    t.raw === DEFAULT_INTRUDER_RAW &&
    t.target === 'https://example.com' &&
    t.name === String(t.id) &&
    t.type === 'sniper' &&
    !t.running &&
    !t.collectionId &&
    (t.results?.length ?? 0) === 0 &&
    JSON.stringify(t.sets) === JSON.stringify([defaultPayloadConfig()])
  );
}

function isPristineTab(t) {
  return (
    !!t &&
    t.raw === DEFAULT_RAW &&
    !t.response &&
    !t.error &&
    (t.history?.length ?? 0) === 0 &&
    !(t.note && t.note.trim()) &&
    !t.group &&
    t.target === 'https://example.com' &&
    t.name === String(t.id)
  );
}

/** Compare dotted version strings (a leading "v" is ignored). >0 if a is newer. */
function compareVersions(a, b) {
  const pa = String(a).replace(/^v/i, '').split('.').map((n) => parseInt(n, 10) || 0);
  const pb = String(b).replace(/^v/i, '').split('.').map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const d = (pa[i] || 0) - (pb[i] || 0);
    if (d) return d < 0 ? -1 : 1;
  }
  return 0;
}

/** The readable/plaintext request to seed a new Repeater / Intruder tab from a saved
 *  item: the decoded view (History saves), then the typed request (Repeater / Intruder
 *  saves), then the wire request. Lets you edit plaintext while encode_* re-encrypts. */
function savedEditableRequest(item) {
  // The stored record keeps any truncation note on purpose: it is how the Organizer
  // pane tells a reader the body goes on, and a saved copy is capped by design (the
  // organizer is one blob rewritten on every edit, so megabyte bodies would make each
  // later write worse). That note must still not leave through a replay, so it is
  // dropped here, at the boundary, rather than at the point it was saved.
  return stripTruncation(item.requestExtension || item.requestOriginal || item.request || '');
}

/** Organizer save fields for a Repeater tab, keeping the Wire / Original / Extension
 *  variants: the typed request stays as Original, the extension-transformed one sent on
 *  the wire is the primary; the arrived response is Wire and its decoded form Extension. */
function repeaterSaveFields(tab) {
  const typed = tab.raw ?? '';
  const sent = tab.response?.requestFinal ?? typed; // Wire = what actually went out
  const resWire = tab.response?.responseOriginal ?? tab.response?.responseRaw ?? '';
  const resDecoded = tab.response?.responseOriginal ? (tab.response?.responseRaw ?? '') : '';
  return {
    name: tab.name,
    target: tab.target,
    request: sent,
    requestOriginal: sent !== typed ? typed : '',
    response: resWire,
    responseExtension: resDecoded,
    status: tab.response?.status ?? null,
    // What the send cost. Null rather than 0 when the tab has never been sent, so the
    // table can say "not recorded" instead of inventing an instant, empty response.
    durationMs: tab.response?.durationMs ?? null,
    length: tab.response?.length ?? null,
  };
}

/** Organizer save fields for one Intruder result. Marked `intruder(each)` so a single
 *  saved result is distinct from saving the whole template. The sent (extension-applied)
 *  request is the primary with the generated one as Original; the arrived response is
 *  Wire and its decoded form Extension. */
function intruderResultSaveFields(tab, r) {
  const generated = r.requestRaw || clearPositions(tab.raw);
  const sent = r.requestFinal ?? generated; // Wire = what actually went out
  const resWire = r.error ? '' : r.responseOriginal ?? r.responseRaw ?? '';
  const resDecoded = r.error ? '' : r.responseOriginal ? (r.responseRaw ?? '') : '';
  return {
    name: `${tab.name} #${r.n}`,
    target: tab.target,
    request: sent,
    requestOriginal: sent !== generated ? generated : '',
    response: resWire,
    responseExtension: resDecoded,
    status: r.status || null,
    // Intruder names the same two numbers timeMs / length in its results table.
    durationMs: r.error ? null : r.timeMs ?? null,
    length: r.error ? null : r.length ?? null,
    label: (r.payloads ?? []).join(', '),
    source: 'intruder(each)',
  };
}

/** Name of the Organizer collection an Intruder run creates (follows the tab name). */
const intruderCollectionName = (tab) => `${tab.name} intruder`;

/** Cap on the message text kept across a whole saved run, so one record can never
 *  balloon the project file. Rows past it keep their table metadata but drop their
 *  request/response text (flagged `trimmed`). */
const RUN_TEXT_CAP = 2_000_000;

/** One row of a saved Intruder run: the table columns plus the message variants, so the
 *  Organizer can show the run as a table and drive the panes from the selected row. */
function intruderRunRows(tab) {
  let used = 0;
  return tab.results.map((r) => {
    const generated = r.requestRaw || '';
    const sent = r.requestFinal || generated;
    const resWire = r.error ? '' : r.responseOriginal || r.responseRaw || '';
    const resDecoded = r.error ? '' : r.responseOriginal ? r.responseRaw || '' : '';
    const row = {
      n: r.n,
      // Spread: the live row is reactive state, and the saved record must be plain data.
      payloads: [...(r.payloads ?? [])],
      status: r.status ?? 0,
      length: r.length ?? 0,
      timeMs: r.timeMs ?? 0,
      error: r.error ?? null,
    };
    const size = sent.length + resWire.length + resDecoded.length;
    if (used + size > RUN_TEXT_CAP) {
      row.trimmed = true;
      return row;
    }
    used += size;
    row.request = sent;
    if (sent !== generated) row.requestOriginal = generated;
    row.response = resWire;
    if (resDecoded) row.responseExtension = resDecoded;
    return row;
  });
}

/** Tabs saved by older versions in localStorage, removed once read. */
function takeLegacyRepeater() {
  try {
    const saved = JSON.parse(localStorage.getItem(LEGACY_REPEATER_KEY));
    localStorage.removeItem(LEGACY_REPEATER_KEY);
    return saved;
  } catch {
    return null;
  }
}

/** Only name/target/raw are worth keeping; responses are re-sent on demand. */
function repeaterSnapshot({ tabs, activeId, groupColors, collapsedGroups }) {
  return {
    activeId,
    groupColors: { ...groupColors },
    collapsedGroups: [...(collapsedGroups ?? [])],
    // A socket tab keeps its address and the frame you were about to send; the live
    // connection is deliberately not persisted, because reopening a project must not
    // quietly reconnect to a target.
    tabs: tabs.map((t) => ({
      id: t.id,
      name: t.name,
      group: t.group,
      target: t.target,
      raw: t.raw,
      note: t.note || '',
      ...(t.kind === 'ws' ? { kind: 'ws', url: t.url ?? '', payload: t.payload ?? '', frameKind: t.frameKind ?? 'text' } : {}),
    })),
  };
}

/**
 * What an Intruder tab is worth keeping with the project: the attack SETUP, never a run.
 *
 * `results` holds up to KEEP_RESPONSES full response bodies per tab, which is exactly how
 * a project file reaches hundreds of megabytes. A run can be repeated; the setup (the
 * template with its positions, the payload sets, the attack type) is the part that took
 * work. `running`/`sent`/`total`/`error`/`selected` describe one run, and `rawMode` is
 * per session by design.
 */
function intruderSnapshot({ tabs, activeId }) {
  return {
    activeId,
    tabs: tabs.map(({ id, name, target, raw, type, sets, concurrency, delayMs, collectionId }) => ({
      id,
      name,
      target,
      raw,
      type,
      sets,
      concurrency,
      delayMs,
      collectionId: collectionId ?? null,
    })),
  };
}

const DEFAULT_RAW = `GET / HTTP/1.1
Host: example.com
User-Agent: ${BRAND.userAgent}
Accept: */*

`;

const MARK = '\u00a7';
const DEFAULT_INTRUDER_RAW = `GET /search?q=${MARK}test${MARK} HTTP/1.1\nHost: example.com\nUser-Agent: ${BRAND.userAgent}\nAccept: */*\n\n`;
// Keep full responses only for the first rows of a run, to bound memory.
const KEEP_RESPONSES = 500;
const RESPONSE_CAP = 200 * 1024;

function makeIntruderTab(id, fields = {}) {
  return {
    id,
    name: String(id),
    target: 'https://example.com',
    raw: DEFAULT_INTRUDER_RAW,
    type: 'sniper',
    sets: [defaultPayloadConfig()],
    concurrency: 10,
    // Milliseconds between two requests leaving, 0 for no throttle. See `pacer`.
    delayMs: 0,
    running: false,
    results: [],
    total: 0,
    sent: 0,
    error: '',
    selected: null,
    // The Organizer collection created from this attack ("Save to Organizer (new
    // collection)"), so renaming the tab renames that collection too.
    collectionId: null,
    // Whether this tab's stored results have been fetched. Per session: a reopened
    // project loads them the first time the tab is shown (see loadIntruderResults).
    resultsLoaded: false,
    // Raw mode: skip extensions for this attack (also drops the per-request Python
    // round trip from a bulk run). Per tab and per session, never persisted.
    rawMode: false,
    ...fields,
  };
}

// How many opened-flow details to keep cached (see loadDetail). Each entry is a
// get_flow result (capped request/response text + image data URL, plus up to a few
// variant copies), so this is the LRU ceiling on detail memory. Arrow-key navigation
// only prefetches +/-2 neighbours, so a few dozen keeps nav instant while bounding
// worst-case memory instead of letting it grow unbounded.
export const DETAIL_CACHE_MAX = 45;

/** Default seconds before a waiting row is badged LATE. 0 disables the escalation. */
export const LATE_AFTER_SEC = 60;

/** Default seconds before Ngintip stops waiting for a response. 0 = never give up. */
export const GIVE_UP_AFTER_SEC = 180;

/** How long incoming flows are batched before History is rebuilt.
 *
 *  Was one animation frame. At 39K flows every rebuild costs several milliseconds per
 *  link of the derived chain, so 60 Hz tailing spent most of a frame redrawing a table
 *  that shows forty rows. 100 ms still reads as live and costs a sixth as much. */
export const FLUSH_MS = 100;

// Both live in the open project, like the MCP switch: how patient to be is a judgement
// about the system under test, so it travels with the engagement rather than with the
// machine. A project that has never been told keeps the defaults above.
const WAIT_LATE_SETTING = 'waitLate';
const GIVE_UP_SETTING = 'giveUp';

class Store {
  view = $state('history');
  // Startup project chooser is shown until the user picks a project.
  chooser = $state(true);
  // 'system' | 'light' | 'dark'; applied to <html data-theme>.
  theme = $state(loadTheme());
  // Opened-flow detail cache ceiling (configurable in Settings > Project).
  detailCacheMax = $state(loadDetailCacheMax());
  lateAfterSec = $state(LATE_AFTER_SEC);
  // Its own field, not part of `config`. `config` is whatever the backend last handed
  // over and is replaced wholesale by getConfig(), which would drop a project-owned
  // value on the floor at launch; this one belongs to the open project.
  giveUpAfterSec = $state(GIVE_UP_AFTER_SEC);

  project = $state({ name: '', path: '' });
  scope = $state.raw([]);
  scopeOnly = $state(false);
  // Which half of History to show: 'all', 'http' (hide sockets) or 'ws' (sockets only).
  // A WebSocket connection is one GET answered 101, and everything it carries arrives
  // afterwards as frames, so mixing the two in one table buries the sockets among
  // thousands of ordinary requests.
  historyKind = $state('all');
  // Match & Replace rules of the open project.
  rules = $state.raw([]);

  // Proxy listeners (several can run at once). Each: { id, host, port, enabled, running }.
  // The backend (list_listeners / start_listeners / ...) is the source of truth; the
  // derived `proxy` getter below exposes the primary one for the rest of the UI.
  listeners = $state([]);
  proxyError = $state(null);
  // Hostname -> IP overrides for direct connections (an app-scoped hosts file). Lives in
  // the app config; edited in Settings and pushed with setHostOverrides().
  hostOverrides = $state([]);
  notice = $state(null);
  // The open Yes/No warning (see confirm()); ConfirmDialog in App renders it.
  confirmDialog = $state.raw(null); // { title, message, items, kind, eyebrow, foot, yes, no, danger, resolve }
  // The open New project dialog (see askNewProject()); NewProjectDialog in App renders it.
  newProjectDialog = $state.raw(null); // { dir, resolve }
  // True while a compressed .ngintipc project is being decompressed (shows overlay).
  decompressing = $state(false);
  // True while the project is being snapshotted + compressed to disk (shows overlay).
  saving = $state(false);
  // App-wide settings (src-tauri/src/config.rs), shared by every project.
  config = $state({ auth: { enabled: false, username: '', password: '' }, upstream: '', invisible: false, autoContentLength: true, mcp: false, mcpPort: 8082, mcpDocsPath: '/docs' });
  // MCP server (lets an LLM drive the app over HTTP).
  mcp = $state({ running: false, port: 8082, docsPath: '/docs' });
  // Browser engine: a Chromium binary the History "Open browser" button launches
  // wired to the proxy. Downloading state drives the Settings progress UI.
  // `proxy` is the { host, port } the OPEN window was launched against. Chromium reads
  // --proxy-server once at launch, so editing the listener afterwards leaves that window
  // talking to an address nobody serves; `browserStranded` below is how the UI notices.
  browser = $state({ path: '', exists: false, flags: '', canDownload: true, downloading: false, downloadPct: null, downloadError: '', opened: false, proxy: null });
  // Chrome DevTools Protocol for the launched browser (per project; default off). When
  // on, the browser is launched with --remote-debugging-port=<port> on 127.0.0.1.
  cdp = $state({ enabled: false, port: 9222 });
  // Browser profiles (per project): `persist` saves the default profile's cookies/history
  // next to the .ngintip; `multi` + `list` give named profiles you can spawn separately.
  profiles = $state({ persist: false, multi: false, list: [] });
  // Lets other views deep-link to a Settings sub-tab (e.g. 'browser').
  settingsSection = $state(null);
  // Auto-save the project every `interval` seconds when enabled (per project).
  // Default: on, every hour (3600s). Saved into the project, so each project keeps its own.
  autoSave = $state({ enabled: true, interval: 3600 });
  // Python extensions: engine on/off, interpreter, venv, loaded scripts, setup log.
  // `held` means the open project asks for extensions to run and NOTHING has been
  // started: see askExtensionConsent().
  extensions = $state({ enabled: false, held: false, python: '', venv: '', venvReady: false, list: [], busy: false, log: '' });

  // Organizer (per project): named collections of saved requests (from History /
  // Repeater / Intruder) plus freeform notes. `viewId` is the collection on screen;
  // `activeId` is where "Save to Organizer" lands (null = none active). Persisted in the
  // project (.ngintip) via ORGANIZER_SETTING and ORGANIZER_NOTES_SETTING.
  organizer = $state({ collections: [], activeId: null, viewId: null, notes: [] });
  // Saved-requests table sort (persisted per project, like historySort). dir: 1 asc, -1 desc.
  organizerSort = $state({ key: 'n', dir: 1 });
  // Credential vault (per project, PLAINTEXT by design): entries kept with the project.
  // Its UI lives in Settings, not the Organizer. Persisted via the VAULT_SETTING key.
  vault = $state({ entries: [] });

  /** The primary listener as a simple { running, host, port }, for the parts of the
   *  UI (Topbar, FlowTable, browser launch) that only care about one address.
   *  running = any listener up; host/port = the first running one, else the first. */
  get proxy() {
    const list = this.listeners;
    const up = list.filter((l) => l.running);
    const primary = up[0] ?? list[0];
    return { running: up.length > 0, host: primary?.host ?? '127.0.0.1', port: primary?.port ?? 8080 };
  }

  /** The { host, port } an open browser was launched against when nothing serves that
   *  address any more, else null.
   *
   *  A browser takes --proxy-server at launch and has no way to be re-pointed, so a
   *  listener that is edited, disabled, deleted or stopped leaves the window sending to
   *  a closed port. Every page in it then fails with ERR_PROXY_CONNECTION_FAILED and
   *  nothing on screen explains why, which is the bug this answers. */
  get browserStranded() {
    const at = this.browser.opened ? this.browser.proxy : null;
    if (!at) return null;
    return proxyReachable(this.listeners, at) ? null : at;
  }

  /** The exposure worth warning about, or null. The backend classifies each bind
   *  address (see `Exposure` in commands.rs); only two cases are surprising enough to
   *  interrupt the user:
   *
   *  - `all`    - bound to every interface, including any that comes up later.
   *  - `tunnel` - bound to a VPN address, so the far side of the tunnel can reach it.
   *
   *  A deliberate bind to one LAN address is not flagged: that is how you drive the
   *  proxy from a phone, and a warning that fires on normal work gets ignored. */
  get exposure() {
    const running = this.listeners.filter((l) => l.running);
    if (running.some((l) => l.exposure === 'all')) return 'all';
    if (running.some((l) => l.exposure === 'tunnel')) return 'tunnel';
    return null;
  }

  /** The listener that raised the current warning, for naming it in the tooltip. */
  get exposedListener() {
    const kind = this.exposure;
    return kind ? (this.listeners.find((l) => l.running && l.exposure === kind) ?? null) : null;
  }

  /** Whether to show the exposure warning at all. */
  get exposed() {
    return this.exposure !== null;
  }

  /** Total saved requests across all Organizer collections (for the sidebar badge). */
  get organizerCount() {
    return this.organizer.collections.reduce((n, c) => n + c.items.length, 0);
  }

  /** Short name of the collection "Save to Organizer" writes into ("Saved" when none is
   *  active), shown as the hint next to that menu item so the target is never a guess. */
  get organizerTargetHint() {
    const name = this.organizer.collections.find((c) => c.id === this.organizer.activeId)?.name ?? 'Saved';
    return name.length > 18 ? `${name.slice(0, 17)}…` : name;
  }

  // Raw (non-deep) state: flows are replaced, never mutated in place.
  flows = $state.raw([]);
  selectedId = $state(null);
  // Extra rows picked with ⌘/⇧-click; always includes selectedId when non-empty.
  selectedIds = $state.raw(new Set());
  filter = $state('');
  // Advanced (structured) History filter and whether its panel is open.
  advOpen = $state(false);
  adv = $state(emptyAdvanced());
  // IDs matched by a body search, or null when not searching bodies.
  bodyHits = $state.raw(null);
  searching = $state(false);
  #searchTimer = null;
  // Sitemap pane in History, and the tree node filtering the table (scheme://host/path).
  sitemapOpen = $state(false);
  sitemapNode = $state(null);
  // Which History columns are visible (per project; see columns.js).
  historyColumns = $state.raw([...DEFAULT_COLUMN_KEYS]);
  // History table sort (persisted per project). dir: 1 asc, -1 desc.
  historySort = $state({ key: 'id', dir: 1 });
  // Hide-by-type filter (per project): categories + custom extensions to hide.
  // Its UI lives in the Advanced panel; the filter always applies.
  historyHide = $state(emptyHide());

  // Passive scan (Burp-style): findings from captured traffic, scanned on demand.
  passive = $state({ scanning: false, done: 0, total: 0 });
  passiveFindings = $state.raw([]);
  #passiveScanned = new Set();
  // Opened-flow detail cache (get_flow results), keyed by id. A Map keeps
  // insertion order so the oldest entry is the LRU eviction target. Concurrent
  // loads for the same id share one in-flight promise.
  #detailCache = new Map();
  #detailInflight = new Map();
  // Built-in regex rules (from passive-rules.js) plus user-added custom rules.
  builtinRules = BUILTIN_RULES;
  // Custom rules added in this project, and built-in rule ids turned off.
  passiveRules = $state.raw([]);
  passiveDisabled = $state.raw([]);
  // Which resources to scan, by extension/content-type (['*'] = everything).
  passiveScope = $state.raw([...DEFAULT_PASSIVE_SCOPE]);
  // Restrict the passive scan to flows whose host is in the project Scope. On by
  // default: a capture holds everything the browser touched, and findings from a CDN
  // or an analytics host are noise you did not ask about. An empty Scope matches
  // everything (see inScope), so this costs nothing until a scope exists.
  passiveInScopeOnly = $state(true);
  // Finding groups the user collapsed (by `${host}${path}` key). Persisted per
  // project so the expanded/collapsed layout survives view switches and restarts.
  passiveCollapsed = $state.raw([]);

  // Decoder view keeps its text (and its multi-step recipe) while switching views.
  decoder = $state({ input: '', output: '', last: null, recipe: [] });
  // Process log (error/warn/info/debug), newest last; unread error/warn count.
  logs = $state.raw([]);
  logsUnread = $state(0);

  // Repeater tabs of the open project. Only name/target/raw are persisted (see saveRepeater).
  repeater = $state({ tabs: [makeTab(1)], activeId: 1, groupColors: {}, collapsedGroups: [] });

  // Intruder attack tabs (in memory for the session).
  intruder = $state({ tabs: [makeIntruderTab(1)], activeId: 1 });
  // App version + the latest published GitHub release, for the sidebar version chip.
  // `newer` is true once a later release is found; checked lazily, once per session.
  update = $state({
    current: BRAND.version,
    latest: null,
    newer: false,
    checking: false,
    checked: false,
    url: `https://github.com/${BRAND.repo}/releases`,
    // Release title, shown in the startup prompt so the user sees what they are getting.
    name: '',
    // The startup prompt has had its turn this session (shown, or deliberately skipped).
    prompted: false,
  });
  // Startup "a newer version exists" dialog. Opened once per session at most, never
  // over the project chooser, and never for a version the user chose to skip.
  updatePrompt = $state(false);

  // Held messages (oldest first), keyed by `key`; a request and its response share `id`.
  // `draft` is the editable copy of the selected one.
  intercept = $state({ enabled: false, responses: false, queue: [], selectedKey: null, draft: '', filter: { rules: [] } });
  // WebSocket intercept: held data messages awaiting Forward/Drop. `draft` edits the
  // selected one's text payload.
  wsIntercept = $state({ enabled: false, queue: [], selectedKey: null, draft: '' });

  // Bumped on every project change. Long-running work captures it and refuses to write
  // its result if the project moved underneath: that is how a passive scan started in one
  // engagement wrote its findings into another engagement's file.
  #projectGen = 0;

  /** History's scroll offset and tail-follow state, kept across tab switches.
   *
   *  Not persisted and not reactive: the table reads it when it mounts and writes it as
   *  you scroll. It exists because leaving History destroys FlowTable, so `follow` came
   *  back as `true` on every return and the table jumped to the newest end. An operator
   *  who had scrolled to a row, stepped over to Repeater and came back lost their place.
   *  It also meant the mount wrote `scrollTop = scrollHeight`, forcing a synchronous
   *  layout of a spacer that is 28 px per flow (over a million pixels at 39K).
   *
   *  `height` is here for a second reason: it is bound to `clientHeight`, which is 0
   *  until the browser has laid the viewport out, so the FIRST render of the table
   *  always built the wrong (tiny) window of rows and was thrown away one frame later.
   *  Seeding it with the height this viewport had last time makes that first render the
   *  right one. A stale value after a window resize is corrected by the binding exactly
   *  as it is today. */
  historyScroll = { top: 0, follow: true, height: 0 };

  #pending = [];
  #flushTimer = null;
  #lastFlush = 0;
  #wsListeners = new Set();
  #repeaterSaved = '';
  #repeaterTimer = null;
  #intruderTimer = null;
  #intruderSaved = '';
  // Debounced autosave of the History scope + advanced filter (per project).
  #historyFilterSaved = '';
  #historyFilterTimer = null;
  // Periodic project auto-save timer (see autoSave / setAutoSave).
  #autoSaveTimer = null;

  /** Call `fn` for each live WebSocket message; returns an unsubscribe function. */
  onWsMessage(fn) {
    this.#wsListeners.add(fn);
    return () => this.#wsListeners.delete(fn);
  }

  init() {
    applyTheme(this.theme);
    let unlisten;
    (async () => {
      this.project = await api.projectInfo();
      await this.#loadRepeater();
      // Sockets the backend still holds from a previous window (a dev reload, a crash).
      // A tab never persists its connection, so nothing can own these any more: close
      // them instead of leaving them recording frames into a flow nobody is watching.
      api
        .wsRepeaterOpenList()
        .then((open) => open.forEach(([connId]) => api.wsRepeaterClose(connId, 1001, 'window reloaded').catch(() => {})))
        .catch(() => {});
      await this.#loadIntruder();
      await this.#loadProjectSettings();
      window.addEventListener('beforeunload', () => {
        this.#flushRepeater();
        this.#flushIntruder();
        this.#flushHistoryFilter();
        this.#flushNotes();
        this.#flushVault();
      });
      this.config = await api.getConfig();
      this.mcp = await api.mcpStatus().catch(() => this.mcp);
      await this.#syncMcp();
      this.browser = { ...this.browser, ...(await api.browserStatus().catch(() => ({}))) };
      this.scope = await api.getScope();
      this.rules = await api.getRules();
      await this.#loadFlows();
      const unlistenFlow = await listen('flow', (e) => this.#enqueue(e.payload));
      const unlistenHeld = await listen('intercept', (e) => this.#onHeld(e.payload));
      const unlistenWs = await listen('ws', (e) => this.#wsListeners.forEach((fn) => fn(e.payload)));
      const unlistenWsHeld = await listen('ws-intercept', (e) => this.#onWsHeld(e.payload));
      // A Repeater socket ending (the server closed it, or the connection dropped).
      const unlistenWsRep = await listen('ws-repeater', (e) => this.#onWsRepeater(e.payload));
      const unlistenMenu = await listen('menu', (e) => this.#onMenu(e.payload));
      const unlistenLog = await listen('log', (e) => this.#onLog(e.payload));
      const unlistenDl = await listen('browser-download', (e) => this.#onBrowserDownload(e.payload));
      // Organizer edits made over MCP.
      const unlistenOrg = await listen('organizer', (e) => this.#onOrganizerChanged(e.payload));
      const unlistenPassive = await listen('passive', (e) => this.#onPassiveChanged(e.payload));
      const unlistenSetting = await listen('setting', (e) => this.#onSettingChanged(e.payload));
      // MCP's history_image: the card is drawn here because the renderer needs a canvas.
      const unlistenRender = await listen('render-flow', (e) => this.#onRenderFlow(e.payload));
      this.logs = await api.getLogs().catch(() => []);
      unlisten = () =>
        (unlistenFlow(),
        unlistenHeld(),
        unlistenWs(),
        unlistenWsHeld(),
        unlistenWsRep(),
        unlistenMenu(),
        unlistenLog(),
        unlistenDl(),
        unlistenOrg(),
        unlistenPassive(),
        unlistenSetting(),
        unlistenRender());

      const held = await api.interceptStatus();
      this.intercept.enabled = held.enabled;
      this.intercept.responses = held.responses;
      held.pending.forEach((item) => this.#onHeld(item));

      const wsHeld = await api.wsInterceptStatus().catch(() => null);
      if (wsHeld) {
        this.wsIntercept.enabled = wsHeld.enabled;
        wsHeld.pending.forEach((item) => this.#onWsHeld(item));
      }

      // Bring up the open project's listeners (idempotent) and reflect their live state.
      this.hostOverrides = Array.isArray(this.config.hostOverrides) ? this.config.hostOverrides : [];
      try {
        this.listeners = await api.syncListeners();
      } catch (e) {
        this.proxyError = String(e);
        this.listeners = await api.listListeners().catch(() => []);
      }

      // NOT where the extension consent prompt goes. The project chooser still owns the
      // screen at this point, and asking which of a project's scripts may run before the
      // operator has even picked a project is a question about nothing. Every way out of
      // the chooser asks instead: chooseContinue, blankProject and #switchProject.

      // Passive scan does NOT start by itself. It reads the body of every captured
      // flow, which on a real engagement is thousands of round trips to the backend
      // and a regex pass over each one, and it decides what the sidebar badge claims.
      // Work that size, over someone else's traffic, waits to be asked for: Passive
      // has a Scan button on its empty state and in its toolbar.

      // Ask GitHub whether a newer release exists. Not awaited: the answer only drives
      // a dialog, and a slow or unreachable GitHub must not delay startup.
      this.promptUpdateAtStartup();
    })();
    return () => unlisten?.();
  }

  // Batch flow events into one update at a time.
  //
  // This used to be one flush per animation frame, i.e. up to 60 a second under load, and
  // each flush gives `flows` a NEW array identity. Every link below it then rebuilds:
  // History's scope filter (4.8 ms on 39K), its text filter (6.6 ms when a query is
  // typed), FlowTable's sort (0.8-1.2 ms) and, with Settings open, the sitemap. Svelte's
  // memoization cannot help, because each link hands the next a fresh array. The table
  // shows about forty rows, so tailing at 10 Hz is indistinguishable from 60 Hz and costs
  // a sixth as much.
  #enqueue(flow) {
    this.#pending.push(flow);
    if (this.#flushTimer != null) return;
    // Leading edge: a flow that arrives after a quiet moment is shown at once, so sending
    // one request in Repeater and watching History still feels immediate. Only a BURST is
    // throttled, which is the case that was costing whole frames.
    const since = Date.now() - this.#lastFlush;
    this.#flushTimer = setTimeout(() => this.#flush(), since >= FLUSH_MS ? 0 : FLUSH_MS - since);
  }

  /** Captured flows batched but not shown yet (see `FLUSH_MS`). */
  get pendingFlows() {
    return this.#pending.length;
  }

  // A flow can arrive twice (preview while streaming, then final): replace by id.
  #flush() {
    this.#flushTimer = null;
    this.#lastFlush = Date.now();
    // `#resetSessionState` empties `#pending` while a flush is still scheduled, so
    // without this an empty flush still copied 39,662 entries and reassigned `flows`,
    // restarting the whole derived chain over data that had not changed.
    if (!this.#pending.length) return;
    const incoming = new Map(this.#pending.map((f) => [f.id, f]));
    this.#pending = [];
    // A re-arrived flow (streaming preview -> final body) may have new content,
    // so drop any cached detail for it before it's shown again.
    this.#invalidateDetails(incoming.keys());
    const next = this.flows.map((f) => {
      const update = incoming.get(f.id);
      if (!update) return f;
      incoming.delete(f.id);
      return update;
    });
    this.flows = incoming.size ? next.concat([...incoming.values()]) : next;
  }

  /** Start all enabled listeners (the global Start / ensure-running). */
  async startProxy() {
    this.proxyError = null;
    try {
      this.listeners = await api.startListeners();
    } catch (e) {
      this.proxyError = String(e);
    }
  }

  /** Stop every running listener (the global Stop). */
  async stopProxy() {
    try {
      this.listeners = await api.stopListeners();
    } catch (e) {
      this.proxyError = String(e);
    }
    this.#warnIfBrowserStranded();
  }

  /** Add a new listener on `host:port` and start it. */
  async addListener(host, port) {
    this.proxyError = null;
    try {
      this.listeners = await api.addListener(host, Number(port));
      // The backend appends the new listener, so it is the last row it reports back.
      this.#warnIfPortMoved(this.listeners.at(-1), Number(port));
    } catch (e) {
      this.proxyError = String(e);
    }
  }

  /** Say so when the backend could not have the port that was asked for.
   *
   *  `bind_proxy` rolls forward up to 20 ports so a busy port cannot keep the app down,
   *  and it only logged the substitution. The listener row then shows a port the operator
   *  never typed, which is the other half of "I changed the port and nothing works": the
   *  device or browser they configured by hand is still pointed at the port they asked
   *  for. */
  #warnIfPortMoved(listener, want) {
    if (!listener?.running || !Number.isFinite(want) || Number(listener.port) === want) return;
    this.#notify(`Port ${want} is in use. This listener is on ${listener.host}:${listener.port} instead.`, true);
  }

  /** Delete a listener by id. */
  async removeListener(id) {
    this.proxyError = null;
    try {
      this.listeners = await api.removeListener(id);
    } catch (e) {
      this.proxyError = String(e);
    }
    this.#warnIfBrowserStranded();
  }

  /** Enable (start) or disable (stop) one listener. */
  async toggleListener(id, enabled) {
    this.proxyError = null;
    try {
      this.listeners = await api.setListenerEnabled(id, enabled);
    } catch (e) {
      this.proxyError = String(e);
    }
    this.#warnIfBrowserStranded();
  }

  /** Edit a listener's host/port (rebinds if it was running). */
  async updateListener(id, host, port) {
    this.proxyError = null;
    try {
      this.listeners = await api.updateListener(id, host, Number(port));
      this.#warnIfPortMoved(this.listeners.find((l) => l.id === id), Number(port));
    } catch (e) {
      // The backend stops the old socket before it binds the new address, so a failure
      // here leaves the listener DOWN on an address that was saved. Reporting the error
      // is not enough on its own; the stranded-browser check below is what tells the
      // operator their open window is now talking to nothing.
      this.proxyError = String(e);
    }
    this.#warnIfBrowserStranded();
  }

  // ---- Hostname overrides (app config) ----
  /** Persist and apply the current hostOverrides list to the backend. */
  async saveHostOverrides() {
    const clean = this.hostOverrides
      .map((o) => ({ host: String(o.host ?? '').trim(), ip: String(o.ip ?? '').trim(), enabled: o.enabled !== false }))
      .filter((o) => o.host || o.ip);
    try {
      await api.setHostOverrides(clean);
    } catch (e) {
      this.#notify(`Failed to save overrides: ${e}`, true);
    }
  }
  addHostOverride() {
    // A blank row; not persisted until it has a host/ip (edits commit on blur).
    this.hostOverrides = [...this.hostOverrides, { host: '', ip: '', enabled: true }];
  }
  updateHostOverride(i, patch) {
    this.hostOverrides = this.hostOverrides.map((o, j) => (j === i ? { ...o, ...patch } : o));
    this.saveHostOverrides();
  }
  removeHostOverride(i) {
    this.hostOverrides = this.hostOverrides.filter((_, j) => j !== i);
    this.saveHostOverrides();
  }

  async clear() {
    const gen = this.#projectGen;
    await api.clearFlows();
    // The backend refuses to empty a project that is no longer the open one; the window
    // must not act as though it had.
    if (gen !== this.#projectGen) return;
    this.flows = [];
    this.selectedId = null;
    this.selectedIds = new Set();
    this.bodyHits = null;
    this.#detailCache.clear();
    this.#detailInflight.clear();
    this.sitemapNode = null;
    // Every finding now points at a request that is gone. `deleteFlows` prunes for the
    // ids it removed and said so in a comment; Clear removes ALL of them and did not,
    // so clearing History left a project full of findings that error when clicked and
    // were persisted again on the next passive action.
    this.passiveFindings = [];
    this.#passiveScanned.clear();
    this.#savePassiveResults();
  }

  // New project: name it first (typed, or a random dated name) in the New project
  // dialog, then it is saved as <folder>/<name>.ngintip straight away. Returns whether
  // a project was created (false if the dialog was cancelled).
  async newProject() {
    const path = await this.askNewProject();
    if (!path) return false;
    // A new project's file does not exist yet, so it can't be opened (that reads
    // from disk and fails, leaving us stuck on the chooser). Instead start a
    // fresh blank project - which loads state and switches to the main view -
    // then write it to the chosen path so it gains a document on disk.
    await this.blankProject();
    return await this.#runSave(() => api.saveProjectAs(path));
  }

  /** Show the New project dialog; resolves the chosen file path, or null if cancelled. */
  askNewProject() {
    this.newProjectDialog?.resolve(null);
    return new Promise((resolve) => {
      this.newProjectDialog = { dir: this.#lastProjectDir(), resolve };
    });
  }

  answerNewProject(path) {
    const d = this.newProjectDialog;
    if (!d) return;
    this.newProjectDialog = null;
    d.resolve(path || null);
  }

  // The folder of the last project saved or opened, offered for the next new one
  // ('' lets the dialog fall back to the default ~/Documents/Ngintip).
  #lastProjectDir() {
    try {
      const d = localStorage.getItem(brandKey('projectDir'));
      if (d) return d;
    } catch {
      /* storage unavailable */
    }
    return dirOf(this.project.path || '');
  }

  #rememberProjectDir(path) {
    const d = dirOf(path || '');
    if (!d) return;
    try {
      localStorage.setItem(brandKey('projectDir'), d);
    } catch {
      /* storage unavailable */
    }
  }

  async openProject() {
    const path = await open({
      title: 'Open project',
      multiple: false,
      directory: false,
      filters: [{ name: `${BRAND.name} project`, extensions: BRAND.openExts }],
    });
    if (path) await this.#switchProject(path);
  }

  /** The chooser's "Continue" button: keep the working copy the last session left.
   *
   *  That working copy is whatever was last opened, so it can be the project somebody
   *  sent you, and continuing it is a project being chosen like any other. The chooser is
   *  dismissed first, so the consent prompt is answered against the project screen rather
   *  than on top of the chooser. */
  async chooseContinue() {
    this.chooser = false;
    await this.askExtensionConsent();
  }

  /**
   * Drop everything belonging to the project being left.
   *
   * These are exactly the fields with no settings key, which is why `#loadProjectSettings`
   * structurally cannot reach them: session state that was never given a project lifetime.
   * The membership test is whether a field carries engagement data or engagement
   * configuration. Theme, split ratios, pane widths, the remembered project folder and the
   * update skip marker all fail that test and are deliberately left alone.
   *
   * Mutated IN PLACE, never reassigned. `IntruderView.svelte:16`, `DecoderView.svelte:5`,
   * `InterceptView.svelte:20` and `:35` each capture their object with a plain `const`, so
   * a reassignment leaves a view that is still mounted rendering the previous project's
   * object. That is not hypothetical: a switch started from the chooser unmounts the
   * views and hides the problem, while File > New or File > Open from inside a live
   * project does not. `#loadRepeater` carries the same note for the same reason.
   */
  async #resetSessionState() {
    // Intruder is NOT reset here any more: it is persisted per project, so it belongs to
    // the reload list (#loadIntruder), which sets it to defaults when a project has none.
    // Resetting a persisted field to a default is its own data-loss bug the moment a
    // debounced writer picks the default up.
    this.comparer.items = [];
    this.comparer.a = null;
    this.comparer.b = null;
    this.decoder.input = '';
    this.decoder.output = '';
    this.decoder.last = null;
    this.decoder.recipe = [];
    this.filter = '';
    // `searching` has to go with `filter`: searchBodies only clears it when the query it
    // started with still matches, and clearing the filter makes that guard fail forever.
    this.searching = false;
    this.pendingFinding = null;
    this.extensions.log = '';
    // release_project killed the browsers; this is the window's half of that teardown.
    this.browser.opened = false;
    this.browser.proxy = null;
    // #syncListeners only ever sets this, so without clearing it here project A's bind
    // failure is still on screen in project B.
    this.proxyError = null;
    // `intercept.filter` is deliberately untouched: it is a per-project setting and
    // #loadInterceptFilter owns it. Resetting it here would race that loader, and the
    // loser decides which traffic gets held.
    this.intercept.enabled = false;
    this.intercept.responses = false;
    this.intercept.queue = [];
    this.intercept.selectedKey = null;
    this.intercept.draft = '';
    this.wsIntercept.enabled = false;
    this.wsIntercept.queue = [];
    this.wsIntercept.selectedKey = null;
    this.wsIntercept.draft = '';
    // The backend already released the previous project's holds (release_project) and
    // left intercept off. Read it back rather than assume, so the window still matches
    // the proxy if anything was held between the release and the switch.
    const held = await api.interceptStatus().catch(() => null);
    if (held) {
      this.intercept.enabled = held.enabled;
      this.intercept.responses = held.responses;
      held.pending.forEach((item) => this.#onHeld(item));
    }
    const wsHeld = await api.wsInterceptStatus().catch(() => null);
    if (wsHeld) {
      this.wsIntercept.enabled = wsHeld.enabled;
      wsHeld.pending.forEach((item) => this.#onWsHeld(item));
    }
  }

  /**
   * Stop every timer that belongs to the project being left.
   *
   * A pending timer is a write scheduled against a project that is about to stop being
   * the open one. `#autoSaveTimer` is the one that bites: `#loadAutoSave` re-arms it at
   * the end of the switch, which makes it look handled, but between the flush and that
   * reload the old timer can fire a save. `#searchTimer` is the quiet one, firing a body
   * search 300 ms later with the previous project's query.
   */
  #stopProjectWork() {
    // A running attack outlives a project switch: its loop holds the old tab object, so
    // it keeps firing at the previous client's target and then writes its results into
    // whichever project is open when it finishes. Stopping it is the fix; the generation
    // check in startAttack is the backstop for a run that ends mid-switch.
    for (const t of this.intruder.tabs) t.running = false;
    for (const t of [this.#repeaterTimer, this.#intruderTimer, this.#historyFilterTimer, this.#notesTimer, this.#vaultTimer, this.#autoSaveTimer, this.#searchTimer, this.#flushTimer]) {
      clearTimeout(t);
    }
    this.#repeaterTimer = null;
    this.#intruderTimer = null;
    this.#historyFilterTimer = null;
    this.#notesTimer = null;
    this.#vaultTimer = null;
    this.#autoSaveTimer = null;
    this.#searchTimer = null;
    // A flush scheduled for the project being closed must not fire into the next one.
    this.#flushTimer = null;
  }

  async blankProject() {
    this.#stopProjectWork();
    await this.#flushRepeater();
    await this.#flushIntruder();
    await this.#flushHistoryFilter();
    await this.#flushNotes();
    await this.#flushVault();
    // Bumped before the call, because the backend swaps the store inside it: anything
    // in flight must see the new generation from the moment the swap can happen.
    const gen = ++this.#projectGen;
    this.project = await api.blankProject();
    await this.#resetSessionState();
    await this.#loadRepeater();
    await this.#loadIntruder();
    await this.#loadProjectSettings();
    await this.#syncMcp();
    this.scope = await api.getScope();
    this.rules = await api.getRules();
    this.#pending = [];
    this.#detailCache.clear();
    this.#detailInflight.clear();
    this.selectedId = null;
    this.selectedIds = new Set();
    this.bodyHits = null;
    this.sitemapNode = null;
    this.historyScroll = { top: 0, follow: true, height: 0 };
    await this.#loadFlows(gen);
    this.logs = await api.getLogs().catch(() => []);
    this.logsUnread = 0;
    await this.#syncListeners();
    this.chooser = false;
    // A blank project carries no extensions, so this is a no-op; kept so every path that
    // loads a project's settings also answers for them.
    await this.askExtensionConsent();
  }

  /** Swap the running listeners over to the project that was just opened or created.
   *  Listeners are saved per project, so the previous one's must not linger. */
  async #syncListeners() {
    try {
      this.listeners = await api.syncListeners();
      this.config = await api.getConfig();
    } catch (e) {
      this.proxyError = String(e);
      this.listeners = await api.listListeners().catch(() => this.listeners);
    }
  }

  async #switchProject(path) {
    // Timers first, so nothing can re-dirty the state behind the flushes.
    this.#stopProjectWork();
    // Finish writing this project's tabs before the file changes underneath.
    await this.#flushRepeater();
    await this.#flushIntruder();
    await this.#flushHistoryFilter();
    await this.#flushNotes();
    await this.#flushVault();
    // A .ngintip is compressed; show the overlay while it's expanded and opened.
    this.decompressing = true;
    try {
      // Let the overlay paint first. Expanding the project file no longer blocks the main
      // thread, but the swap that follows it still does: `release_project`, the store
      // switch and `adopt` (which starts the project's extension workers) all run on the
      // IPC thread, so the overlay has to be on screen before any of that starts.
      await new Promise((r) => setTimeout(r, 60));
      const gen = ++this.#projectGen;
      this.project = await api.openProject(path);
      await this.#resetSessionState();
      this.#rememberProjectDir(path);
      await this.#loadRepeater();
    await this.#loadIntruder();
      await this.#loadProjectSettings();
      await this.#syncMcp();
      this.scope = await api.getScope();
      this.rules = await api.getRules();
      this.#pending = [];
      this.#detailCache.clear();
      this.#detailInflight.clear();
      this.selectedId = null;
      this.selectedIds = new Set();
      this.bodyHits = null;
      this.sitemapNode = null;
      this.historyScroll = { top: 0, follow: true, height: 0 };
      await this.#loadFlows(gen);
      this.logs = await api.getLogs().catch(() => []);
      this.logsUnread = 0;
      await this.#syncListeners();
      this.chooser = false;
    } catch (e) {
      this.#notify(String(e), true);
    } finally {
      this.decompressing = false;
    }
    // After the overlay is down, so the dialog is not sitting on top of it. This is the
    // path that matters: the project was chosen from disk, and it may be somebody else's.
    await this.askExtensionConsent();
  }

  #onHeld(item) {
    const it = this.intercept;
    if (it.queue.some((q) => q.key === item.key)) return;
    it.queue.push(item);
    if (it.selectedKey == null) this.selectHeld(item.key);
  }

  selectHeld(key) {
    const item = this.intercept.queue.find((q) => q.key === key);
    this.intercept.selectedKey = item?.key ?? null;
    this.intercept.draft = item?.raw ?? '';
  }

  async toggleInterceptResponses() {
    const on = !this.intercept.responses;
    await api.setInterceptResponses(on);
    this.intercept.responses = on;
  }

  async toggleIntercept() {
    const enabled = !this.intercept.enabled;
    await api.setIntercept(enabled);
    this.intercept.enabled = enabled;
    // Disabling releases everything on the backend side.
    if (!enabled) {
      this.intercept.queue = [];
      this.selectHeld(null);
    }
  }

  /** Forward the selected message; `holdResponse` also holds the response to a request. */
  async forwardHeld({ holdResponse = false } = {}) {
    const it = this.intercept;
    const item = it.queue.find((q) => q.key === it.selectedKey);
    if (!item) return;
    // The body is shown beautified for readability, but beautifying is not an edit:
    // forward the EXACT wire bytes unless the content actually changed (draft differs
    // from both the raw wire and its beautified form). Only a real edit is sent on
    // (and re-encoded by any interceptor extension).
    const raw = item.raw ?? '';
    const pretty = prettyBody(raw);
    const unchanged = it.draft === raw || (pretty != null && it.draft === pretty);
    await api.interceptForward(item.key, unchanged ? null : it.draft, holdResponse && item.phase === 'request');
    this.#removeHeld(item.key);
  }

  async dropHeld() {
    const key = this.intercept.selectedKey;
    if (key == null) return;
    await api.interceptDrop(key);
    this.#removeHeld(key);
  }

  async forwardAllHeld() {
    const keys = this.intercept.queue.map((q) => q.key);
    await Promise.all(keys.map((key) => api.interceptForward(key)));
    this.intercept.queue = this.intercept.queue.filter((q) => !keys.includes(q.key));
    this.selectHeld(this.intercept.queue[0]?.key ?? null);
  }

  #removeHeld(key) {
    const it = this.intercept;
    const i = it.queue.findIndex((q) => q.key === key);
    if (i === -1) return;
    it.queue.splice(i, 1);
    this.selectHeld((it.queue[i] ?? it.queue[i - 1])?.key ?? null);
  }

  // ---- WebSocket intercept (mirrors the HTTP intercept queue above) ----
  #onWsHeld(item) {
    const it = this.wsIntercept;
    if (it.queue.some((q) => q.key === item.key)) return;
    it.queue.push(item);
    if (it.selectedKey == null) this.selectWsHeld(item.key);
  }

  selectWsHeld(key) {
    const item = this.wsIntercept.queue.find((q) => q.key === key);
    this.wsIntercept.selectedKey = item?.key ?? null;
    this.wsIntercept.draft = item?.text ?? '';
  }

  async toggleWsIntercept() {
    const enabled = !this.wsIntercept.enabled;
    await api.setWsIntercept(enabled);
    this.wsIntercept.enabled = enabled;
    if (!enabled) {
      this.wsIntercept.queue = [];
      this.selectWsHeld(null);
    }
  }

  /** Forward the selected WebSocket message; edited text is sent unless unchanged. */
  async forwardWsHeld() {
    const it = this.wsIntercept;
    const item = it.queue.find((q) => q.key === it.selectedKey);
    if (!item) return;
    await api.wsInterceptForward(item.key, it.draft === item.text ? null : it.draft);
    this.#removeWsHeld(item.key);
  }

  async dropWsHeld() {
    const key = this.wsIntercept.selectedKey;
    if (key == null) return;
    await api.wsInterceptDrop(key);
    this.#removeWsHeld(key);
  }

  async forwardAllWsHeld() {
    const keys = this.wsIntercept.queue.map((q) => q.key);
    await Promise.all(keys.map((key) => api.wsInterceptForward(key)));
    this.wsIntercept.queue = this.wsIntercept.queue.filter((q) => !keys.includes(q.key));
    this.selectWsHeld(this.wsIntercept.queue[0]?.key ?? null);
  }

  #removeWsHeld(key) {
    const it = this.wsIntercept;
    const i = it.queue.findIndex((q) => q.key === key);
    if (i === -1) return;
    it.queue.splice(i, 1);
    this.selectWsHeld((it.queue[i] ?? it.queue[i - 1])?.key ?? null);
  }

  // The single History search matches summary fields (path/method/status/host…)
  // immediately and, debounced, also full-text searches request/response bodies -
  // the two are unioned in the table. Called on every keystroke.
  searchFilter() {
    clearTimeout(this.#searchTimer);
    this.bodyHits = null; // summary matches show right away; body matches catch up
    const q = this.filter.trim();
    if (!q) {
      this.searching = false;
      return;
    }
    this.searching = true;
    this.#searchTimer = setTimeout(() => this.searchBodies(), 300);
  }

  async searchBodies() {
    clearTimeout(this.#searchTimer);
    const q = this.filter.trim();
    if (!q) {
      this.searching = false;
      return;
    }
    this.searching = true;
    try {
      const hits = new Set(await api.searchFlows(q));
      // Ignore stale results if the query changed while the search was in flight.
      if (this.filter.trim() === q) this.bodyHits = hits;
    } catch {
      /* leave summary matches in place */
    } finally {
      if (this.filter.trim() === q) this.searching = false;
    }
  }

  async saveUpstream(url) {
    this.config.upstream = await api.setUpstream(url);
  }

  /**
   * Seconds Ngintip waits for a response before it stops waiting; 0 = never stop.
   *
   * Unlike the LATE badge this is a real deadline, not a label: the request is
   * actually dropped at that point and the row records that Ngintip is the one who
   * stopped. That is what makes a status change here honest, and it is also why the
   * default is off. A proxy with a deadline of its own can hide the slow endpoint an
   * operator is trying to measure.
   */
  async setGiveUpAfter(seconds) {
    const n = Math.max(0, Math.min(86400, Math.round(Number(seconds) || 0)));
    // Saved before it is applied, and the two failures are reported separately.
    //
    // This used to await the live push first and do everything else after it. One
    // rejected invoke then threw the lot away at once: the state, the saved setting,
    // and the rejection itself, which nothing was catching. What the operator saw was
    // a form holding a number that had never reached the proxy or the project, with no
    // error anywhere to say so. Persisting first means the worst case is a value that
    // applies on the next project load instead of one that disappears.
    this.giveUpAfterSec = n;
    try {
      await api.setSetting(GIVE_UP_SETTING, { seconds: n });
    } catch (e) {
      this.#notify(`Could not save the response deadline: ${e}`, true);
    }
    try {
      await api.setGiveUpAfter(n);
    } catch (e) {
      this.#notify(`Saved, but the proxy kept its previous deadline: ${e}`, true);
    }
  }

  async setInvisible(enabled) {
    await api.setInvisible(enabled);
    this.config.invisible = enabled;
  }

  async setAutoContentLength(enabled) {
    await api.setAutoContentLength(enabled);
    this.config.autoContentLength = enabled;
  }

  /** Persist the fixed worker-thread count (0 = auto / one per core). Applies next launch. */
  async setThreads(threads) {
    const n = Math.max(0, Math.min(256, Math.round(Number(threads) || 0)));
    await api.setThreads(n);
    this.config.threads = n;
  }

  async setMcp(enabled, port, docsPath) {
    this.mcp = await api.setMcp(enabled, Number(port) || 8082, docsPath || '/docs');
    this.config.mcp = enabled;
    this.config.mcpPort = this.mcp.port;
    this.config.mcpDocsPath = this.mcp.docsPath;
    // Remembered by THIS project only; other and new projects keep their own switch.
    api.setSetting(MCP_SETTING, { enabled: !!this.mcp.running }).catch(() => {});
  }

  /** MCP is opt-in per project: start or stop the server to match the open project's
   *  own switch, so it is never carried into another project (a new one has no switch,
   *  so MCP is off there). Port and docs path stay app-wide. Runs on launch, on a new /
   *  blank project and on every project switch. */
  async #syncMcp() {
    const want = (await api.getSetting(MCP_SETTING).catch(() => null))?.enabled === true;
    if (want === !!this.mcp.running) return;
    try {
      this.mcp = await api.setMcp(want, this.mcp.port || 8082, this.mcp.docsPath || '/docs');
      this.config.mcp = want;
    } catch (e) {
      this.#notify(`MCP server: ${e}`, true);
    }
  }

  // ---- browser engine -------------------------------------------------------

  #mergeBrowser(status) {
    if (status) this.browser = { ...this.browser, ...status };
  }

  async setBrowserPath(path, flags) {
    try {
      this.#mergeBrowser(await api.setBrowser(path ?? '', flags ?? ''));
    } catch (e) {
      this.#notify(String(e), true);
    }
  }

  async detectBrowser() {
    try {
      this.#mergeBrowser(await api.detectBrowser());
      this.#notify(this.browser.exists ? `Found a browser: ${this.browser.path}` : 'No installed browser found', !this.browser.exists);
    } catch (e) {
      this.#notify(String(e), true);
    }
  }

  async downloadBrowser() {
    if (this.browser.downloading) return;
    this.browser = { ...this.browser, downloading: true, downloadPct: 0, downloadError: '' };
    try {
      this.#mergeBrowser(await api.downloadBrowser());
      this.#notify('Browser downloaded and ready');
    } catch (e) {
      this.browser = { ...this.browser, downloadError: String(e) };
      this.#notify(String(e), true);
    } finally {
      this.browser = { ...this.browser, downloading: false };
    }
  }

  #onBrowserDownload(p) {
    if (!p) return;
    if (p.error) this.browser = { ...this.browser, downloadError: p.error, downloading: false };
    else if (p.done) this.browser = { ...this.browser, downloadPct: 100 };
    else this.browser = { ...this.browser, downloadPct: p.pct ?? this.browser.downloadPct };
  }

  /** Open Settings straight on the proxy listener section (the topbar LAN warning
   *  points here, since that is where the exposure and auth are configured). */
  openListenerSettings() {
    this.settingsSection = 'listener';
    this.view = 'settings';
  }

  /** Launch the pentest browser (from the History toolbar). Ensures the proxy is
   *  running; if no browser is configured, sends the user to set one up. Resolves true
   *  when a window was launched. */
  async openPentestBrowser(url, profile) {
    if (!this.browser.exists) {
      this.#notify('Set up a browser first (Settings > Browser Engine)', true);
      this.settingsSection = 'browser';
      this.view = 'settings';
      return false;
    }
    // The last bind failure, read BEFORE the start attempt: `startProxy` clears it on the
    // way in, and a port that was already reported as in use is the most useful thing
    // there is to say about why nothing is listening.
    const lastError = this.proxyError;
    if (!this.proxy.running) await this.startProxy();
    // Launching into an address nothing is listening on is worse than not launching: the
    // window opens, looks fine, and fails every page with ERR_PROXY_CONNECTION_FAILED,
    // which reads as a broken app. Refuse with the reason, and land on the screen that
    // fixes it. `startProxy` above has already had its chance, so reaching here means
    // there is a configuration problem and not merely a stopped proxy.
    const blocked = whyNoListener(this.listeners, this.proxyError || lastError);
    if (blocked) {
      this.#notify(`${blocked} No browser was opened.`, true);
      this.openListenerSettings();
      return false;
    }
    const { host, port } = this.proxy;
    // A named profile is explicit; otherwise use the persistent default when enabled,
    // else a throwaway profile (null).
    const prof = profile !== undefined ? profile : this.profiles.persist ? 'default' : null;
    try {
      const cdpPort = this.cdp.enabled ? this.cdp.port : null;
      await api.launchBrowser(proxyUrl(host, port), url ?? null, cdpPort, prof);
      // Remember where this window was pointed, so a later listener edit can be seen to
      // have stranded it (see `browserStranded`).
      this.browser = { ...this.browser, opened: true, proxy: { host, port } };
      this.#notify(prof ? `Browser launched (profile "${prof}") - traffic recorded` : 'Browser launched - its traffic is now recorded');
      return true;
    } catch (e) {
      this.#notify(String(e), true);
      return false;
    }
  }

  /** Say so when a listener change has just stranded the open browser. Called after
   *  every listener mutation: the window cannot follow the proxy to a new address, and
   *  staying silent is what made this look like a bug in the browser engine. */
  #warnIfBrowserStranded() {
    const at = this.browserStranded;
    if (at) this.#notify(strandedMessage(at, this.listeners), true);
  }

  async saveAuth(auth) {
    await api.setAuth(auth);
    this.config.auth = { ...auth };
  }

  async saveRules(rules) {
    await api.setRules(rules);
    this.rules = rules;
  }

  /** Add one host pattern to the project scope (no-op if already present). */
  async addScope(pattern) {
    if (!pattern || this.scope.includes(pattern)) return;
    await this.saveScope([...this.scope, pattern]);
  }

  async saveScope(patterns) {
    this.scope = await api.setScope(patterns);
  }

  /** How many History flows fall OUTSIDE the current project scope (0 when the scope is
   *  empty, since an empty scope means everything is in scope). */
  outOfScopeCount() {
    if (!this.scope.length) return 0;
    let n = 0;
    for (const f of this.flows) if (!inScope(this.scope, f.host)) n++;
    return n;
  }

  /** Delete every History flow whose host is NOT in the current (saved) project scope.
   *  No-op when the scope is empty. When `resetIds` is set, the flow-id counter is reseeded
   *  afterwards so numbering compacts. Returns how many were deleted. */
  async deleteOutOfScope(resetIds = false) {
    if (!this.scope.length) return 0;
    const ids = this.flows.filter((f) => !inScope(this.scope, f.host)).map((f) => f.id);
    if (!ids.length) {
      this.#notify('No out-of-scope requests to delete');
      return 0;
    }
    const done = await this.deleteFlows(ids);
    // Report what happened, not what was asked for. And do NOT reseed the id counter
    // when the delete was aborted: by then it would reseed the project that is open now,
    // down to its own MAX(id), and flows already in flight above that would be
    // overwritten by later ones through INSERT OR REPLACE.
    if (!done) return 0;
    if (resetIds) await api.resetFlowIds().catch(() => {});
    this.#notify(`Deleted ${done} out-of-scope request${done === 1 ? '' : 's'}${resetIds ? ' and reset flow ids' : ''}`);
    return done;
  }

  /** Delete History flows after a Yes/No warning. Every UI path that removes flows (the
   *  Delete key, the row menu) goes through here; deleteFlows itself stays unprompted for
   *  internal callers that already asked. Resolves true when they were deleted. */
  async askDeleteFlows(ids) {
    if (!ids?.length) return false;
    const n = ids.length;
    const count = n.toLocaleString('en-US');
    const all = n > 1 && n === this.flows.length;
    const ok = await this.confirm({
      title: n === 1 ? `Delete request #${ids[0]}?` : `Delete ${all ? 'all ' : ''}${count} requests?`,
      message: `${n === 1 ? 'It is' : 'They are'} removed from History for good, with ${n === 1 ? 'its response and findings' : 'their responses and findings'}. This cannot be undone.`,
      yes: n === 1 ? 'Yes, delete' : `Yes, delete ${count}`,
    });
    if (ok) await this.deleteFlows(ids);
    return ok;
  }

  /** The History "Clear" button: wipe every flow, after a Yes/No warning. */
  async askClear() {
    const n = this.flows.length;
    if (!n) return false;
    const ok = await this.confirm({
      title: `Clear all ${n.toLocaleString('en-US')} requests from History?`,
      message: 'Every captured request and response in this project is deleted. This cannot be undone.',
      yes: 'Yes, clear History',
    });
    if (ok) await this.clear();
    return ok;
  }

  async deleteFlows(ids) {
    if (!ids.length) return;
    // The project this delete belongs to. A short delete means the project CHANGED, so
    // applying these ids to the list afterwards would remove rows from the new project's
    // History that were never deleted; id ranges between projects overlap almost exactly.
    const gen = this.#projectGen;
    let gone;
    try {
      const done = await api.deleteFlows(ids);
      if (gen !== this.#projectGen) {
        this.#notify('Delete stopped: another project was opened', true);
        return 0;
      }
      // The backend stops at a project switch and reports how far it got. Applying the
      // whole list regardless would leave History claiming rows are gone that are still
      // in the project file.
      const n = Number.isInteger(done) ? done : ids.length;
      gone = new Set(ids.slice(0, n));
      if (n < ids.length) {
        this.#notify(`Deleted ${n} of ${ids.length}; the project changed before the rest were removed`, true);
      }
    } catch (e) {
      // A failure partway leaves an unknown number deleted, so re-read rather than guess
      // which rows survived. Guessing is how History starts disagreeing with the file.
      this.#notify(`Delete failed: ${e}`, true);
      await this.#loadFlows(gen).catch(() => false);
      return 0;
    }
    // Move selection to the next remaining row so keyboard deletion can continue.
    const i = this.flows.findIndex((f) => f.id === this.selectedId);
    this.flows = this.flows.filter((f) => !gone.has(f.id));
    if (gone.has(this.selectedId)) this.selectedId = (this.flows[i] ?? this.flows[i - 1])?.id ?? null;
    this.selectedIds = new Set();
    // Drop passive findings for the removed flows so they can't become "ghost"
    // findings that point at a request no longer in History.
    if (this.passiveFindings.some((f) => gone.has(f.flowId))) {
      this.passiveFindings = this.passiveFindings.filter((f) => !gone.has(f.flowId));
    }
    for (const id of gone) this.#passiveScanned.delete(id);
    this.#invalidateDetails([...gone]);
    this.#savePassiveResults();
    return gone.size;
  }

  /** IDs an action should apply to: the multi-selection, else the single selected row. */
  get targetIds() {
    if (this.selectedIds.size) return [...this.selectedIds];
    return this.selectedId == null ? [] : [this.selectedId];
  }

  /** Cached flow detail, or null if it hasn't been loaded (synchronous peek). */
  peekDetail(id) {
    return id == null ? null : this.#detailCache.get(id) ?? null;
  }

  /**
   * Replace History with the open project's flow list, dropping a list that arrives
   * after the project moved underneath.
   *
   * Every project mints flow ids from 1 (`next_id` seeds from its own MAX(id)), so the
   * id ranges of two engagements overlap almost exactly. A list fetched under project A
   * and assigned after B was opened therefore looks perfectly valid: the rows are
   * numbered like B's, and clicking one asks B for that id and gets a DIFFERENT request
   * back. A note or a highlight saved from such a row lands on an unrelated flow. This
   * is the same reason `clear` and `deleteFlows` already carry the generation.
   */
  async #loadFlows(gen = this.#projectGen) {
    const flows = await api.listFlows();
    if (gen !== this.#projectGen) return false;
    this.flows = flows;
    return true;
  }

  /**
   * Flow detail (get_flow), served from cache when possible so re-opening a
   * request is instant. Concurrent calls for the same id share one request, and
   * the result is cached (LRU, capped at DETAIL_CACHE_MAX).
   */
  async loadDetail(id) {
    if (id == null) return null;
    const hit = this.#detailCache.get(id);
    if (hit !== undefined) {
      // Refresh LRU position: delete + re-insert moves it to the newest slot.
      this.#detailCache.delete(id);
      this.#detailCache.set(id, hit);
      return hit;
    }
    const inflight = this.#detailInflight.get(id);
    if (inflight) return inflight;
    // `#detailCache.clear()` on a swap cannot cancel a request that is already in the
    // air, and the id it was issued for exists in the next project too. Without this the
    // reply would be cached under the new project and shown as its flow.
    const gen = this.#projectGen;
    const p = api
      .getFlow(id)
      .then((d) => {
        this.#detailInflight.delete(id);
        if (gen !== this.#projectGen) return null;
        if (d) this.#cacheDetail(id, d);
        return d;
      })
      .catch((e) => {
        this.#detailInflight.delete(id);
        throw e;
      });
    this.#detailInflight.set(id, p);
    return p;
  }

  /** Warm the cache for a row the user is likely to open next (hover, neighbour). */
  prefetchDetail(id) {
    if (id == null || this.#detailCache.has(id) || this.#detailInflight.has(id)) return;
    this.loadDetail(id).catch(() => {}); // best effort; a real open will surface errors
  }

  #cacheDetail(id, detail) {
    this.#detailCache.set(id, detail);
    while (this.#detailCache.size > this.detailCacheMax) {
      this.#detailCache.delete(this.#detailCache.keys().next().value);
    }
  }

  /** Change how many opened-flow details stay cached in memory (persisted per machine). */
  /**
   * Seconds a request may be out before History badges it LATE. 0 turns the
   * escalation off and the row stays WAIT however long it takes.
   *
   * Changing this never touches a stored row: it is read at render time, so it
   * applies to flows already captured as well as new ones, and turning it off puts
   * every row straight back to WAIT.
   */
  async setLateAfterSec(n) {
    const v = Math.max(0, Math.min(86400, Math.round(Number(n) || 0)));
    this.lateAfterSec = v;
    // Said out loud if it fails. A setting that silently does not persist is worse
    // than one that refuses: the form keeps showing the number, so there is nothing
    // to notice until the value is quietly gone on the next project load.
    try {
      await api.setSetting(WAIT_LATE_SETTING, { seconds: v });
    } catch (e) {
      this.#notify(`Could not save the late threshold: ${e}`, true);
    }
  }

  setDetailCacheMax(n) {
    const v = Math.max(5, Math.round(Number(n) || DETAIL_CACHE_MAX));
    this.detailCacheMax = v;
    try {
      localStorage.setItem(brandKey('detailCache'), String(v));
    } catch {
      /* not critical */
    }
    while (this.#detailCache.size > v) this.#detailCache.delete(this.#detailCache.keys().next().value);
  }

  // Drop cached details for flows that changed or went away, so the viewer never
  // shows stale bytes. Called on delete, on a streaming flow's final update, etc.
  #invalidateDetails(ids) {
    for (const id of ids) {
      this.#detailCache.delete(id);
      this.#detailInflight.delete(id);
    }
  }

  /** Row click. `rows` is the visible order, used for ⇧-click ranges. */
  selectRow(id, { toggle = false, range = false } = {}, rows = []) {
    if (range && this.selectedId != null) {
      const a = rows.findIndex((f) => f.id === this.selectedId);
      const b = rows.findIndex((f) => f.id === id);
      if (a !== -1 && b !== -1) {
        const [lo, hi] = a < b ? [a, b] : [b, a];
        this.selectedIds = new Set(rows.slice(lo, hi + 1).map((f) => f.id));
        return; // keep the anchor row's detail open
      }
    }
    if (toggle) {
      const next = new Set(this.selectedIds.size ? this.selectedIds : [this.selectedId].filter((x) => x != null));
      next.has(id) ? next.delete(id) : next.add(id);
      this.selectedIds = next;
      // Deselected the open row: show another selected one instead.
      if (!next.has(id)) {
        this.selectedId = [...next].at(-1) ?? null;
        return;
      }
    } else {
      this.selectedIds = new Set();
    }
    this.selectedId = id;
  }

  /** Whether any of `ids` is highlighted.
   *
   *  One pass over History against a Set, not a `.find` per id. The old shape was
   *  O(selection x history), and since `.some` only short-circuits when it finds a
   *  colour, the WORST case is the common one: nothing highlighted. On a select-all of
   *  39,662 rows that is ~1.5 billion comparisons, measured at 2.2 s, spent purely to
   *  decide whether one context-menu item is greyed out. */
  hasColor(ids) {
    if (ids.length === 1) return !!this.flows.find((f) => f.id === ids[0])?.color;
    const want = new Set(ids);
    return this.flows.some((f) => want.has(f.id) && f.color);
  }

  /** Highlight (or clear) every flow in `ids`.
   *
   *  One command, not one per flow. This used to be `Promise.all(ids.map(...))` with a
   *  `this.flows.find()` inside the map, which on a select-all of 39,662 rows meant a
   *  2.1 s lookup loop AND 39,662 commands in flight, each taking the store mutex on the
   *  IPC thread. The notes are no longer read here at all: the backend leaves them
   *  alone, so there is nothing to look up. */
  async setColorMany(ids, color) {
    if (!ids.length) return;
    // These ids only mean something in the project they were selected from.
    const gen = this.#projectGen;
    let done;
    try {
      done = await api.setFlowColors(ids, color);
    } catch (e) {
      this.#notify(`Could not save the highlight: ${e}`, true);
      return;
    }
    if (gen !== this.#projectGen) return;
    // The backend stops at a project switch and reports how far it got, in id order.
    const applied = Number.isInteger(done) && done < ids.length ? ids.slice(0, done) : ids;
    const set = new Set(applied);
    this.flows = this.flows.map((f) => (set.has(f.id) ? { ...f, color } : f));
    this.#invalidateDetails(set);
    if (applied.length < ids.length) {
      this.#notify(`Highlighted ${applied.length} of ${ids.length}; the project changed before the rest`, true);
    }
  }

  async setFlowMeta(id, { note, color }) {
    const flow = this.flows.find((f) => f.id === id);
    if (!flow) return;
    const next = { ...flow, note: note ?? flow.note, color: color ?? flow.color };
    await api.setFlowMeta(id, next.note, next.color);
    this.flows = this.flows.map((f) => (f.id === id ? next : f));
    this.#invalidateDetails([id]);
  }

  async exportHar() {
    const path = await save({
      title: 'Export HAR',
      defaultPath: `${this.project.name || BRAND.id}.har`,
      filters: [{ name: 'HTTP Archive', extensions: ['har'] }],
    });
    if (!path) return;
    try {
      const count = await api.exportHar(path);
      this.#notify(`Exported ${count} requests to HAR`);
    } catch (e) {
      this.#notify(String(e), true);
    }
  }

  async exportBurp() {
    const path = await save({
      title: 'Export Burp XML',
      defaultPath: `${this.project.name || BRAND.id}.xml`,
      filters: [{ name: 'Burp items', extensions: ['xml'] }],
    });
    if (!path) return;
    try {
      const count = await api.exportBurp(path);
      this.#notify(`Exported ${count} requests to Burp XML`);
    } catch (e) {
      this.#notify(String(e), true);
    }
  }

  // Save (compress) the project to its current .ngintip document; falls back to
  // "Save as" when the project hasn't been saved to a file yet. Returns whether
  // the project was actually written (false if a Save-as dialog was cancelled).
  async saveProject() {
    // No document yet: prompt for a path (don't mask real save errors as "no doc").
    if (!this.project.path) return await this.saveProjectAs();
    try {
      return await this.#runSave(() => api.saveProject(), { rethrow: true });
    } catch (e) {
      if (!String(e).includes(STALE_DOC)) {
        this.#notify(String(e), true);
        return false;
      }
      // The file is not the one this window opened or last wrote. Overwriting is a
      // real choice (it discards whatever is there now), so it is the user's to make.
      const ok = await this.confirm({
        title: 'This project file changed on disk',
        message: `${saveError(e)}\n\nOverwrite it with this window's project, or cancel and use "Save project as" to keep both.`,
        yes: 'Overwrite',
        no: 'Cancel',
      });
      if (!ok) return false;
      return await this.#runSave(() => api.saveProject(true));
    }
  }

  // Choose a path and save (compress) the project to it as a .ngintip document.
  // Returns whether it was saved (false if cancelled or on error).
  async saveProjectAs() {
    const path = await save({
      title: 'Save project as',
      defaultPath: `${this.project.name || 'untitled'}.${BRAND.ext}`,
      filters: [{ name: `${BRAND.name} project`, extensions: [BRAND.ext] }],
    });
    if (!path) return false;
    return await this.#runSave(() => api.saveProjectAs(path));
  }

  // Shared save path: show the saving overlay, flush pending work, then save. The
  // backend does the snapshot + compression off the main thread, so the UI (and
  // this overlay's animation) stays responsive instead of freezing.
  async #runSave(fn, { rethrow = false } = {}) {
    this.saving = true;
    try {
      // The overlay paints while the (non-blocking, off-thread) save runs.
      await this.#flushRepeater();
      await this.#flushIntruder();
      await this.#flushHistoryFilter();
      await this.#flushNotes();
      await this.#flushVault();
      const r = await fn();
      this.project = { name: r.name, path: r.path };
      this.#rememberProjectDir(r.path);
      this.#notify(`Saved ${r.name} - ${r.summary}`);
      return true;
    } catch (e) {
      // `rethrow` lets the caller handle a refusal itself (see saveProject), with the
      // saving overlay already down, so a confirmation is not shown behind it.
      if (rethrow) throw e;
      this.#notify(String(e), true);
      return false;
    } finally {
      this.saving = false;
      // Any save (manual or auto) resets the auto-save countdown, so it fires `interval`
      // after the latest save rather than on a fixed wall-clock cadence.
      this.#restartAutoSave();
    }
  }

  // Close the current project and return to the project chooser. The working copy
  // stays on disk (in the app data dir), so nothing is lost - Save writes it out
  // to a .ngintip document.
  async closeProject() {
    clearTimeout(this.#autoSaveTimer);
    this.#autoSaveTimer = null;
    await this.#flushRepeater();
    await this.#flushIntruder();
    await this.#flushHistoryFilter();
    await this.#flushNotes();
    await this.#flushVault();
    // Closing the project also closes any browser this app launched.
    await api.closeLaunchedBrowsers().catch(() => {});
    this.browser = { ...this.browser, opened: false, proxy: null };
    this.view = 'history';
    this.chooser = true;
  }

  #noticeTimer = null;
  #notify(text, error = false) {
    this.notice = { text, error };
    // One timer, replaced each time. Each toast used to leave its own behind, so a
    // toast shown shortly after another was taken off screen by the OLDER one's timer
    // - sometimes a few hundred milliseconds after it appeared.
    clearTimeout(this.#noticeTimer);
    this.#noticeTimer = setTimeout(() => (this.notice = null), 3500);
  }

  /** Public transient toast (thin wrapper over the internal notifier). */
  notify(text, error = false) {
    this.#notify(text, error);
  }

  /** Ask before something destructive: shows the Yes/No warning dialog and resolves true
   *  only on an explicit "Yes" (No, Escape or a click outside resolve false). A newer ask
   *  replaces one still open, declining it.
   *
   *  `items`, `kind`, `eyebrow` and `foot` are for a prompt that has to show what the
   *  answer applies to rather than only warn about it; ConfirmDialog documents each and
   *  renders `kind: 'consent'` as a sheet instead of an alert. Every word lives here. */
  confirm({ title, message = '', items = null, kind = null, eyebrow = '', foot = '', yes = 'Yes, delete', no = 'No', danger = true } = {}) {
    this.confirmDialog?.resolve(false);
    return new Promise((resolve) => {
      this.confirmDialog = { title, message, items, kind, eyebrow, foot, yes, no, danger, resolve };
    });
  }

  answerConfirm(ok) {
    const d = this.confirmDialog;
    if (!d) return;
    this.confirmDialog = null;
    d.resolve(ok);
  }

  cycleTheme() {
    const order = ['system', 'light', 'dark'];
    this.theme = order[(order.indexOf(this.theme) + 1) % order.length];
    applyTheme(this.theme);
    try {
      localStorage.setItem(brandKey('theme'), this.theme);
    } catch {
      // not critical
    }
  }

  #onLog(entry) {
    // Bounded ring buffer; replaced (not mutated) so the table re-renders.
    const next = this.logs.length >= 2000 ? this.logs.slice(this.logs.length - 1999) : this.logs.slice();
    next.push(entry);
    this.logs = next;
    if (this.view !== 'logs' && (entry.level === 'error' || entry.level === 'warn')) this.logsUnread++;
  }

  async clearLogs() {
    await api.clearLogs();
    this.logs = [];
  }

  async deleteLogs(ids) {
    if (!ids.length) return;
    await api.deleteLogs(ids);
    const set = new Set(ids);
    this.logs = this.logs.filter((l) => !set.has(l.id));
  }

  seenLogs() {
    this.logsUnread = 0;
  }

  // Native File menu items (see build_menu in lib.rs) map to these actions.
  #onMenu(action) {
    ({
      new: () => this.newProject(),
      open: () => this.openProject(),
      save: () => this.saveProject(),
      save_as: () => this.saveProjectAs(),
      close_project: () => this.closeProject(),
      export_har: () => this.exportHar(),
      export_burp: () => this.exportBurp(),
    })[action]?.();
  }

  async flowBody(id, side) {
    return (await api.flowBody(id, side)) ?? '';
  }

  /** Image preview data URL, fetched on demand (Preview tab). */
  async flowImage(id) {
    return (await api.flowImage(id)) ?? null;
  }

  /** Hex dump of a flow body, fetched on demand (Pretty view for binary). */
  async flowHex(id, side) {
    return (await api.flowHex(id, side)) ?? '';
  }

  /**
   * The flows a scan would read right now: never scanned, inside the passive resource
   * scope, and (when "In scope only") on a host in the project Scope. One definition,
   * so the button's count and the scan itself cannot disagree.
   *
   * Out-of-scope flows are left unscanned rather than marked done, so widening the
   * scope later and scanning again picks them up.
   */
  #passiveTodo() {
    return this.flows.filter(
      (f) =>
        !this.#passiveScanned.has(f.id) &&
        flowInScope(f, this.passiveScope) &&
        (!this.passiveInScopeOnly || inScope(this.scope, f.host)),
    );
  }

  /** How many flows a Scan would read now (what the Scan button offers to do). */
  get passivePending() {
    return this.#passiveTodo().length;
  }

  /** How many flows this project has already scanned (findings or not). */
  get passiveScannedCount() {
    return this.#passiveScanned.size;
  }

  #resetPassive() {
    this.#passiveScanned = new Set();
    this.passiveFindings = [];
    this.passive = { scanning: false, done: 0, total: 0 };
  }

  clearPassive() {
    this.#resetPassive();
    this.passiveCollapsed = [];
    this.#savePassiveResults();
    this.#savePassiveCollapsed();
  }

  /** Remove findings by their unique `key`. The scanned-flow set is left intact,
   *  so an incremental scan won't resurrect what was deliberately deleted. */
  deletePassiveFindings(keys) {
    const set = keys instanceof Set ? keys : new Set(keys);
    if (!set.size) return;
    this.passiveFindings = this.passiveFindings.filter((f) => !set.has(f.key));
    this.#savePassiveResults();
  }

  /** Copy findings (defaults to all) to the clipboard as readable text. */
  copyPassiveFindings(findings) {
    const list = Array.isArray(findings) ? findings : this.passiveFindings;
    if (!list.length) return;
    const text = list
      .map((f) => `${(f.severity || '').toUpperCase().padEnd(6)} ${f.title}\t${f.match}\t${f.method || ''} ${f.host || ''}${f.path || ''} [${f.where}]`)
      .join('\n');
    this.copyText(text, `${list.length} finding${list.length === 1 ? '' : 's'}`);
  }

  async #loadPassiveConfig() {
    const rules = await api.getSetting(PASSIVE_RULES_SETTING).catch(() => null);
    const disabled = await api.getSetting(PASSIVE_DISABLED_SETTING).catch(() => null);
    const findings = await api.getSetting(PASSIVE_FINDINGS_SETTING).catch(() => null);
    const scanned = await api.getSetting(PASSIVE_SCANNED_SETTING).catch(() => null);
    const scope = await api.getSetting(PASSIVE_SCOPE_SETTING).catch(() => null);
    const inScopeOnly = await api.getSetting(PASSIVE_INSCOPE_SETTING).catch(() => null);
    const collapsed = await api.getSetting(PASSIVE_COLLAPSED_SETTING).catch(() => null);
    this.passiveRules = Array.isArray(rules) ? rules : [];
    this.passiveDisabled = Array.isArray(disabled) ? disabled : [];
    this.passiveScope = Array.isArray(scope) ? scope : [...DEFAULT_PASSIVE_SCOPE];
    // `!== false`, not `=== true`: a project saved before this was the default has no
    // stored value, and should get the default rather than the old behaviour. Only an
    // explicit "off" turns it off.
    this.passiveInScopeOnly = inScopeOnly !== false;
    this.passiveCollapsed = Array.isArray(collapsed) ? collapsed : [];
    // Findings and which flows were scanned are historical: kept in the .ngintip.
    this.passiveFindings = Array.isArray(findings) ? findings : [];
    this.#passiveScanned = new Set(Array.isArray(scanned) ? scanned : []);
    this.passive = { scanning: false, done: 0, total: 0 };
  }

  /**
   * An MCP `passive_scan` replaced the stored findings.
   *
   * Reloaded wholesale rather than merged, because that is what the write was:
   * `passive_scan` rebuilds the array from every captured flow and replaces it, so there
   * is no "both sides have part of the truth" to reconcile. Without this the agent's
   * findings were never shown and the operator's next passive action wrote the window's
   * stale copy back over them.
   */
  async #onPassiveChanged(payload) {
    const findings = await api.getSetting(PASSIVE_FINDINGS_SETTING).catch(() => null);
    const scanned = await api.getSetting(PASSIVE_SCANNED_SETTING).catch(() => null);
    if (!Array.isArray(findings)) return;
    this.passiveFindings = findings;
    this.#passiveScanned = new Set(Array.isArray(scanned) ? scanned : []);
    const n = Number.isInteger(payload?.findings) ? payload.findings : findings.length;
    this.#notify(`Passive scan over MCP: ${n} finding${n === 1 ? '' : 's'}`);
  }

  /**
   * An MCP tool replaced a per-project setting this window also caches.
   *
   * The window is a write-through cache for these: it holds a copy and writes the whole
   * value back on any edit. So without reloading, the agent's change is both invisible
   * and erased by the operator's next click. `scope` is the one that matters most,
   * because `deleteOutOfScope` decides which flows to DELETE from this cached copy.
   */
  async #onSettingChanged(payload) {
    const key = payload?.key;
    if (key === SCOPE_SETTING) {
      this.scope = await api.getScope().catch(() => this.scope);
      this.#notify(`Target scope changed over MCP: ${this.scope.length || 'everything'} in scope`);
    } else if (key === PASSIVE_RULES_SETTING) {
      const rules = await api.getSetting(PASSIVE_RULES_SETTING).catch(() => null);
      if (Array.isArray(rules)) this.passiveRules = rules;
      this.#notify('Passive rules changed over MCP');
    }
  }

  #savePassiveRules() {
    api.setSetting(PASSIVE_RULES_SETTING, this.passiveRules).catch((e) => this.#notify(`Failed to save rules: ${e}`, true));
  }

  #savePassiveDisabled() {
    api.setSetting(PASSIVE_DISABLED_SETTING, this.passiveDisabled).catch(() => {});
  }

  /** Set which resources passive scan looks at (list of extensions, or ['*']). */
  setPassiveScope(scope) {
    this.passiveScope = Array.isArray(scope) ? scope : [...DEFAULT_PASSIVE_SCOPE];
    api.setSetting(PASSIVE_SCOPE_SETTING, this.passiveScope).catch(() => {});
  }

  /** Toggle restricting the passive scan to hosts in the project Scope. */
  setPassiveInScopeOnly(on) {
    this.passiveInScopeOnly = !!on;
    api.setSetting(PASSIVE_INSCOPE_SETTING, this.passiveInScopeOnly).catch(() => {});
  }

  // Persist findings + scanned flow ids so results are historical (bounded).
  #savePassiveResults() {
    const findings = this.passiveFindings.slice(-10000);
    api.setSetting(PASSIVE_FINDINGS_SETTING, findings).catch(() => {});
    api.setSetting(PASSIVE_SCANNED_SETTING, [...this.#passiveScanned]).catch(() => {});
  }

  #savePassiveCollapsed() {
    api.setSetting(PASSIVE_COLLAPSED_SETTING, this.passiveCollapsed).catch(() => {});
  }

  /** Whether a finding group (by `${host}${path}` key) is collapsed. */
  passiveGroupCollapsed(key) {
    return this.passiveCollapsed.includes(key);
  }

  /** Expand/collapse one finding group; persisted per project. */
  togglePassiveGroup(key) {
    this.passiveCollapsed = this.passiveCollapsed.includes(key)
      ? this.passiveCollapsed.filter((k) => k !== key)
      : [...this.passiveCollapsed, key];
    this.#savePassiveCollapsed();
  }

  /** Replace the collapsed set (used by Expand all / Collapse all); persisted. */
  setPassiveCollapsed(keys) {
    this.passiveCollapsed = [...new Set(keys)];
    this.#savePassiveCollapsed();
  }

  /** Add a custom passive rule to this project. Returns '' or a validation error. */
  addPassiveRule({ title, severity = 'medium', pattern, flags = '' }) {
    const err = ruleError({ pattern, flags });
    if (err) return err;
    const rule = {
      id: `custom-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`,
      title: (title || '').trim() || 'Custom rule',
      severity,
      pattern,
      flags,
      custom: true,
      enabled: true,
    };
    this.passiveRules = [...this.passiveRules, rule];
    this.#savePassiveRules();
    return '';
  }

  removePassiveRule(id) {
    this.passiveRules = this.passiveRules.filter((r) => r.id !== id);
    this.#savePassiveRules();
  }

  toggleCustomRule(id) {
    this.passiveRules = this.passiveRules.map((r) => (r.id === id ? { ...r, enabled: r.enabled === false } : r));
    this.#savePassiveRules();
  }

  ruleEnabled(id) {
    return !this.passiveDisabled.includes(id);
  }

  toggleBuiltinRule(id) {
    this.passiveDisabled = this.passiveDisabled.includes(id)
      ? this.passiveDisabled.filter((r) => r !== id)
      : [...this.passiveDisabled, id];
    this.#savePassiveDisabled();
  }

  /** The rules that will actually run: enabled built-ins + enabled custom rules. */
  effectiveRules() {
    return [
      ...this.builtinRules.filter((r) => !this.passiveDisabled.includes(r.id)),
      ...this.passiveRules.filter((r) => r.enabled !== false),
    ];
  }

  /** How many high/medium findings there are (drives the sidebar badge). */
  get passiveAlerts() {
    return this.passiveFindings.filter((f) => f.severity === 'high' || f.severity === 'medium').length;
  }

  /**
   * Scan captured flows for secrets and risky headers. Only flows not scanned
   * yet are processed unless `rescan` is set. Bodies are fetched per flow, so
   * progress is reported as it goes.
   */
  async scanPassive({ rescan = false } = {}) {
    if (this.passive.scanning) return;
    if (rescan) this.#resetPassive();
    const todo = this.#passiveTodo();
    if (!todo.length) {
      this.passive = { ...this.passive, scanning: false };
      return;
    }
    this.passive = { scanning: true, done: 0, total: todo.length };
    // Which project this scan belongs to. A scan over thousands of flows outlives a
    // project switch easily, and its accumulator holds the findings of the project it
    // started in.
    const gen = this.#projectGen;
    const compiled = compileRules(this.effectiveRules());
    // What THIS scan found, kept apart from the stored set. The old code snapshotted the
    // stored array at the start and assigned the snapshot back at the end, which erased
    // anything written in between: an MCP `passive_scan`, or a finding deleted in the UI.
    const found = [];
    let done = 0;
    let cursor = 0;
    // Fetch bodies concurrently: getFlow is one IPC round-trip each, so doing them
    // one-at-a-time is the bottleneck. A small pool keeps the backend busy without
    // flooding it. The regex work between awaits is synchronous, so the shared
    // accumulator needs no locking.
    const scanOne = async (f) => {
      if (gen !== this.#projectGen) return; // project changed: stop, and mark nothing
      this.#passiveScanned.add(f.id);
      try {
        const d = await api.getFlow(f.id);
        if (!d) return;
        for (const item of scanFlow({ requestRaw: d.requestRaw, responseRaw: d.responseRaw, compiled })) {
          found.push({
            ...item,
            flowId: f.id,
            method: f.method,
            host: f.host,
            path: f.path,
            status: f.status,
            key: `${f.id}|${item.type}|${item.where}|${item.match}`,
          });
        }
      } catch {
        // skip flows that fail to load
      }
      done++;
      if (done % 16 === 0 && gen === this.#projectGen) {
        this.#mergeFindings(found);
        this.passive = { scanning: true, done, total: todo.length };
      }
    };
    const worker = async () => {
      while (cursor < todo.length) await scanOne(todo[cursor++]);
    };
    await Promise.all(Array.from({ length: Math.min(12, todo.length) }, worker));
    // Discard rather than save: these findings describe the project that was open when
    // the scan started, and #loadPassiveConfig has already loaded the new one's.
    if (gen !== this.#projectGen) return;
    this.#mergeFindings(found);
    this.passiveFindings = this.passiveFindings
      .slice()
      .sort((a, b) => SEVERITY_ORDER[a.severity] - SEVERITY_ORDER[b.severity] || a.flowId - b.flowId);
    this.passive = { scanning: false, done, total: todo.length };
    this.#savePassiveResults();
  }

  /**
   * Fold this scan's findings into the stored set, keyed by `key`.
   *
   * Merging rather than replacing, because two writers own this array: the window and an
   * MCP `passive_scan`. Replacing it with a snapshot taken before the scan started is how
   * an agent's findings were silently erased. `key` is `flowId|type|where|match`, so
   * re-finding the same thing is idempotent.
   */
  // The key index `#mergeFindings` works from, and the array it was built from. Keeping
  // them is what makes a merge cost the size of the batch instead of the size of the
  // project: a scan merges every 16 flows, so on a project with 10.000 findings the old
  // code built a 10.000-entry Map a few hundred times to fold in a handful of rows.
  // Identity is the test for staleness, which is correct here because every other writer
  // (delete, project switch, an MCP `passive_scan`) assigns a NEW array rather than
  // mutating this one.
  #findingKeys = null;
  #findingKeysFrom = null;

  #mergeFindings(found) {
    if (!found.length) return;
    if (this.#findingKeysFrom !== this.passiveFindings || !this.#findingKeys) {
      this.#findingKeys = new Map(this.passiveFindings.map((f, i) => [f.key, i]));
      this.#findingKeysFrom = this.passiveFindings;
    }
    // A fresh array because `passiveFindings` is `$state.raw`: the pane redraws on the
    // new reference, not on a mutation of the old one.
    const next = this.passiveFindings.slice();
    for (const f of found) {
      const at = this.#findingKeys.get(f.key);
      if (at === undefined) {
        this.#findingKeys.set(f.key, next.length);
        next.push(f);
      } else {
        next[at] = f;
      }
    }
    this.passiveFindings = next;
    this.#findingKeysFrom = next;
  }

  // A finding whose match History should highlight once the flow's detail loads.
  pendingFinding = $state(null);

  // Jump from a finding to its request in History. `finding` (optional) is the
  // finding to highlight (its match is searched in the request/response pane).
  showFinding(flowId, finding = null) {
    this.view = 'history';
    if (!this.flows.some((f) => f.id === flowId)) {
      this.#notify(`Request #${flowId} is no longer in History (it was deleted)`, true);
      return;
    }
    // Keep the user's History filters (scope, hide-types, Advanced, search) intact.
    // The request/response detail is driven by the selected id (from all flows, not
    // the filtered table), so it shows even when a filter would hide the row. If a
    // filter is hiding it, say so instead of wiping their filters.
    if (this.filtersActive && !this.#flowVisible(flowId)) {
      this.#notify(`Request #${flowId} is hidden by an active History filter - showing its detail below`);
    }
    // Highlight the match in the right pane once History has loaded the detail.
    this.pendingFinding = finding ? { flowId, where: finding.where, match: finding.match } : null;
    this.selectRow(flowId);
  }

  /** Whether a flow currently passes the History scope filter (a cheap proxy for
   *  "is it visible"; full advanced/text filtering lives in the view). */
  #flowVisible(flowId) {
    const f = this.flows.find((x) => x.id === flowId);
    if (!f) return false;
    if (this.scopeOnly && this.scope.length && !inScope(this.scope, f.host)) return false;
    if (this.historyKind !== 'all' && isWebSocket(f) !== (this.historyKind === 'ws')) return false;
    return true;
  }

  // Put a highlighted snippet (e.g. from an HTTP/S response) into the full
  // Decoder and switch to it. The recipe is kept so the same pipeline can be
  // reused on the new input.
  sendStringToDecoder(text) {
    this.decoder.input = text ?? '';
    this.decoder.output = '';
    this.decoder.last = null;
    this.view = 'decoder';
  }

  // Comparer (Burp-style): a session list of captured messages, with two picked
  // for a side-by-side diff. Kept in memory so it survives switching tabs.
  comparer = $state({ items: [], a: null, b: null });
  #comparerSeq = 0;

  /** Add a message to the Comparer list; auto-fills the A then B slots. */
  addToComparer(text, label, kind = '') {
    const item = { id: `cmp-${++this.#comparerSeq}`, label: label || `Item ${this.comparer.items.length + 1}`, kind, text: text ?? '' };
    this.comparer.items = [...this.comparer.items, item];
    if (this.comparer.a == null) this.comparer.a = item.id;
    else if (this.comparer.b == null && this.comparer.b !== item.id) this.comparer.b = item.id;
    this.#notify(`Sent to Comparer (${this.comparer.items.length})`);
    return item.id;
  }

  /** Fetch a flow's request/response raw and add it to the Comparer. */
  async sendFlowToComparer(id, side) {
    const detail = await this.loadDetail(id);
    if (!detail) return;
    const f = this.flows.find((x) => x.id === id);
    const where = side === 'request' ? 'req' : 'res';
    const label = `#${id} ${where}${f ? ` ${f.method} ${f.host}${f.path}` : ''}`;
    // The whole message: a diff of two capped views reports "identical" for two bodies
    // that differ only past 256 KB, and shows the truncation note as a shared line.
    this.addToComparer(await this.messageForAction(id, detail, side), label, where);
  }

  /** Add a blank item to type/paste into directly (returns its id). */
  newComparerItem() {
    const item = { id: `cmp-${++this.#comparerSeq}`, label: `Item ${this.comparer.items.length + 1}`, kind: 'text', text: '' };
    this.comparer.items = [...this.comparer.items, item];
    if (this.comparer.a == null) this.comparer.a = item.id;
    else if (this.comparer.b == null) this.comparer.b = item.id;
    return item.id;
  }

  removeComparerItem(itemId) {
    this.comparer.items = this.comparer.items.filter((it) => it.id !== itemId);
    if (this.comparer.a === itemId) this.comparer.a = null;
    if (this.comparer.b === itemId) this.comparer.b = null;
  }

  clearComparer() {
    this.comparer = { items: [], a: null, b: null };
  }

  async copyText(text, what) {
    try {
      await navigator.clipboard.writeText(text);
      this.#notify(`${what} copied`);
    } catch (e) {
      this.#notify(`Gagal menyalin: ${e}`, true);
    }
  }

  /**
   * A flow's request or response as the bytes to ACT on: uncapped, and with none of
   * the viewer's truncation prose inside it.
   *
   * `get_flow` serves the 256 KB view. That is right for a pane that must open
   * instantly, and wrong for every caller that replays, exports or saves the message:
   * those would put a fraction of the body on the wire with "[truncated: showing the
   * first 262144 bytes; use Show all for the rest]" as its final bytes, and Repeater's
   * auto Content-Length recomputes to match, so the send succeeds without complaint
   * and the replay looks like it worked.
   *
   * The extra round-trip only happens for a message the backend marked as capped, and
   * `#warnIfPartial` reports the one case where even this text is incomplete.
   */
  async messageForAction(id, detail, side) {
    const shown = (side === 'request' ? detail.requestRaw : detail.responseRaw) ?? '';
    const capped = side === 'request' ? detail.requestTruncatedView : detail.responseTruncatedView;
    if (!capped) return shown;
    this.#warnIfPartial(detail, side);
    // Falls back to the view rather than to nothing: a flow with no response on file
    // renders as an explanatory placeholder, which is worth more than an empty pane.
    return (await api.flowMessage(id, side)) || shown;
  }

  /** Say so when capture itself stopped short, because then no fetch can complete the
   *  message and the bytes about to be replayed are genuinely not the whole exchange.
   *  Silence here is what made the capped view dangerous in the first place. */
  #warnIfPartial(detail, side) {
    const partial = side === 'request' ? detail.requestStoredPartial : detail.responseStoredPartial;
    if (!partial) return;
    const what = side === 'request' ? 'request' : 'response';
    // No byte count here on purpose: body::CAPTURE_LIMIT lives in Rust, and a number
    // copied into this string would keep claiming 8 MB after someone changed it.
    this.#notify(`This ${what} body was larger than the capture limit, so only its start was ever kept`, true);
  }

  /** The request a Send/Copy action should work from: the decoded view an extension
   *  produced (so you edit plaintext and encode_* re-encrypts on send), else the real
   *  wire request at full length. Variants are stored whole, so they need no fetch. */
  async #requestForAction(id, detail) {
    return detail.variants?.reqExtension || (await this.messageForAction(id, detail, 'request'));
  }

  curlFor(detail, raw = null) {
    const { scheme, host } = detail.summary;
    return toCurl(raw ?? detail.requestRaw, `${scheme}://${host}`);
  }

  async copyCurl(id) {
    const detail = await api.getFlow(id);
    if (!detail) return;
    // The whole request, or the command silently exports a prefix of the upload it
    // claims to reproduce.
    const raw = await this.messageForAction(id, detail, 'request');
    await this.copyText(this.curlFor(detail, raw), 'cURL command');
  }

  /** Copy a flow's request or response body (the full, uncapped body). */
  async copyBody(id, side) {
    const body = await this.flowBody(id, side);
    await this.copyText(body, side === 'request' ? 'Request body' : 'Response body');
  }

  async sendFlowToRepeater(id) {
    const detail = await api.getFlow(id);
    if (detail) this.sendToRepeater(detail, await this.#requestForAction(id, detail));
  }

  async sendFlowToIntruder(id) {
    const detail = await api.getFlow(id);
    if (!detail) return;
    const { scheme, host } = detail.summary;
    // Positions are marked on the decoded request when an extension produced one, so
    // encode_* re-encrypts each attack request on send (same as Send to Repeater).
    this.sendToIntruder({ target: `${scheme}://${host}`, raw: await this.#requestForAction(id, detail) });
  }

  /** Look up the latest published release on GitHub and flag if it is newer than the
   *  running version. Runs at most once per session (pass true to force a recheck).
   *  Network failure is silent: the chip just shows the current version. */
  async checkUpdate(force = false) {
    const u = this.update;
    if (u.checking || (u.checked && !force)) return;
    u.checking = true;
    // A check the user asked for must say something either way. The automatic one stays
    // quiet: being offline at launch is normal and does not deserve a toast.
    let told = !force;
    try {
      const res = await fetch(`https://api.github.com/repos/${BRAND.repo}/releases/latest`, {
        headers: { Accept: 'application/vnd.github+json' },
      });
      if (res.ok) {
        const data = await res.json();
        const latest = String(data.tag_name || '').replace(/^v/i, '').trim();
        if (latest) {
          u.latest = latest;
          u.newer = compareVersions(latest, u.current) > 0;
          u.name = String(data.name || '').trim();
          if (data.html_url) u.url = data.html_url;
          // Leave a trace in the Logs view either way, so "was I told about an update?"
          // is answerable after the dialog is gone. Failures stay silent below: being
          // offline is normal and does not deserve a log line every launch.
          api
            .appLog(
              u.newer ? 'info' : 'debug',
              'update',
              u.newer
                ? `update available: v${latest} (running v${u.current})`
                : `up to date (v${u.current})`,
            )
            .catch(() => {});
        }
      }
      if (force) {
        this.#notify(
          !res.ok
            ? `Could not reach GitHub (HTTP ${res.status})`
            : u.newer
              ? `Update available: v${u.latest}`
              : `You are on the latest release (v${u.current})`,
          !res.ok,
        );
        told = true;
      }
    } catch {
      // offline, blocked, or no releases yet: keep showing the current version only
    } finally {
      u.checking = false;
      u.checked = true;
      if (!told) this.#notify('Could not reach GitHub to check for updates', true);
    }
  }

  /** localStorage key holding the one version the user pressed "Skip" on. */
  get #skippedVersionKey() {
    return brandKey('update.skipped');
  }

  /** Open the startup update dialog, unless there is nothing to say, it has already had
   *  its turn this session, or the user skipped this version (or an even newer one). */
  #maybePromptUpdate() {
    const u = this.update;
    if (!u.newer || !u.latest || u.prompted) return;
    let skipped = null;
    try {
      skipped = localStorage.getItem(this.#skippedVersionKey);
    } catch {
      // private mode / blocked storage: treat it as "nothing skipped" and still prompt
    }
    if (skipped && compareVersions(u.latest, skipped) <= 0) return;
    u.prompted = true;
    this.updatePrompt = true;
  }

  /** Run the update check and, when a newer release exists, prompt for it. Called at
   *  startup; deliberately not awaited, so a slow GitHub never holds up the app. */
  async promptUpdateAtStartup() {
    await this.checkUpdate();
    this.#maybePromptUpdate();
  }

  /** "Download": open the release page, then close the dialog. */
  downloadUpdate() {
    this.openReleases();
    this.updatePrompt = false;
  }

  /** "Remind me later": gone for this session, back on the next launch. */
  dismissUpdate() {
    this.updatePrompt = false;
  }

  /** "Skip this version": stay quiet until something newer than this is published. */
  skipUpdate() {
    const v = this.update.latest;
    this.updatePrompt = false;
    if (!v) return;
    try {
      localStorage.setItem(this.#skippedVersionKey, v);
    } catch {
      // can't persist: the prompt simply comes back next launch
    }
    api.appLog('info', 'update', `skipped v${v}; no reminder until a newer release`).catch(() => {});
  }

  /** Open the releases page (the newer release when there is one) in the browser. */
  openReleases() {
    api.openUrl(this.update.url || `https://github.com/${BRAND.repo}/releases`).catch(() => {});
  }

  /** `raw` is the request to seed the tab with, already resolved by the caller (the
   *  decoded view when an extension produced one, else the full wire request). It is
   *  passed in rather than read off `detail` because the detail carries the capped
   *  VIEW of the request, which must never be what gets replayed. Callers that have
   *  no id to fetch from (a test, a synthetic flow) may omit it and get that view. */
  sendToRepeater(detail, raw = null) {
    const { scheme, host, status, path } = detail.summary;
    raw = raw ?? detail.variants?.reqExtension ?? detail.requestRaw;
    // A handshake is the one request that cannot be replayed: the 101 is spent the
    // moment it is answered, and a tab holding one can only ever answer "unsupported
    // scheme ws". Whatever asked for this - the menu, Cmd+R, a button elsewhere -
    // means the socket at that address, so that is what opens.
    if (status === 101 || isHandshakeRequest(raw)) {
      this.addWsRepeaterTab({ name: host, url: socketAddress(scheme, host, path || requestPath(raw)) });
      return;
    }
    this.addRepeaterTab({ name: host, target: `${scheme}://${host}`, raw });
  }

  addRepeaterTab(fields = {}) {
    const rep = this.repeater;
    // Seeding the first real request (Send to Repeater / Ctrl+R from History, or from
    // Intercept/Intruder): if the only tab is still the untouched default, fill it in
    // place instead of opening a second tab beside the empty one. The "+" button passes
    // no raw, so a deliberate blank tab is never consumed this way.
    if (fields.raw != null && rep.tabs.length === 1 && isPristineTab(rep.tabs[0])) {
      const t = rep.tabs[0];
      api.clearRepeaterHistory(t.id).catch(() => {}); // the id is reused; drop stale history
      Object.assign(t, makeTab(t.id, fields));
      rep.activeId = t.id;
      this.view = 'repeater';
      return;
    }
    const id = Math.max(0, ...rep.tabs.map((t) => t.id)) + 1;
    rep.tabs.push(makeTab(id, fields));
    rep.activeId = id;
    this.view = 'repeater';
  }

  // ---- Repeater sockets ----------------------------------------------------------
  //
  // A socket tab is the same Repeater, with frames instead of a request. Opening one
  // records a flow (see src-tauri/src/wsrepeater.rs), so the frame list below is the
  // ordinary WebSocket viewer pointed at that flow id, and everything else in the app
  // sees the traffic without being told about any of this.

  /** Open a socket tab for `url` ("Open socket in Repeater" on a 101 flow lands here). */
  addWsRepeaterTab({ name = '', url = '' } = {}) {
    const address = String(url || '').replace(/^http/, 'ws');
    this.addRepeaterTab({
      kind: 'ws',
      name: name || address.replace(/^wss?:\/\//, '').split('/')[0] || 'socket',
      target: address,
      url: address,
      raw: '',
      payload: '',
    });
  }

  /**
   * Turn an HTTP tab holding a handshake into a socket tab on the same address.
   *
   * The raw request is dropped on purpose: a handshake is generated fresh by whoever
   * opens the socket (a new key every time), so keeping the old one would only invite
   * editing bytes that are about to be overwritten.
   */
  openTabAsSocket(tab) {
    if (!tab || tab.kind === 'ws') return;
    const base = String(tab.target || '').trim().replace(/\/+$/, '').replace(/^http/i, 'ws');
    const url = `${base}${requestPath(tab.raw)}`;
    Object.assign(tab, {
      kind: 'ws',
      url,
      target: url,
      raw: '',
      response: null,
      error: null,
      payload: '',
      frameKind: 'text',
      connId: null,
      flowId: null,
      handshake: '',
      wsState: 'idle',
      closedBy: '',
      closeCode: 1000,
    });
  }

  /** The socket tab holding `connId`, if any. */
  #wsTabOf(connId) {
    return this.repeater.tabs.find((t) => t.kind === 'ws' && t.connId === connId) ?? null;
  }

  /**
   * The backend saying a socket ended on its own: the server closed it, or the
   * connection dropped.
   *
   * Without this the tab kept claiming "open" after the far end hung up, Send stayed
   * enabled, and the only way to find out was an error from a frame that never left.
   */
  #onWsRepeater(ev) {
    if (!ev || ev.state !== 'closed') return;
    const tab = this.#wsTabOf(ev.connId);
    if (!tab) return;
    tab.connId = null;
    tab.wsState = 'closed';
    tab.closedBy = 'server';
  }

  /** Connect the tab's socket. Errors land on the tab, where the operator is looking. */
  async connectWsTab(tab) {
    if (!tab || tab.connId || tab.wsState === 'connecting') return false;
    tab.sending = true;
    tab.wsState = 'connecting';
    tab.error = null;
    tab.closedBy = '';
    try {
      const open = await api.wsRepeaterOpen(tab.url);
      tab.connId = open.connId;
      tab.flowId = open.flowId;
      tab.handshake = open.handshake ?? '';
      tab.wsState = 'open';
      this.#notify(`Socket open (${open.status}) - frames are recorded as flow #${open.flowId}`);
      return true;
    } catch (e) {
      tab.error = String(e?.message ?? e);
      tab.wsState = tab.flowId ? 'closed' : 'idle';
      return false;
    } finally {
      tab.sending = false;
    }
  }

  /**
   * Send the tab's payload as one frame. `binary` reads the payload as hex.
   *
   * An unconnected tab connects first: typing a frame and pressing Send is the whole
   * gesture, and making that two gestures is how the panel felt broken.
   */
  async sendWsFrame(tab, kind = null) {
    if (!tab) return;
    if (!tab.connId && !(await this.connectWsTab(tab))) return;
    const frame = kind ?? tab.frameKind ?? 'text';
    tab.error = null;
    try {
      if (frame === 'binary') {
        const hex = String(tab.payload || '').replace(/[^0-9a-f]/gi, '');
        if (hex.length % 2) throw new Error('a binary frame needs an even number of hex digits');
        const bytes = Uint8Array.from(hex.match(/../g) ?? [], (h) => parseInt(h, 16));
        await api.wsRepeaterSend(tab.connId, 'binary', null, btoa(String.fromCharCode(...bytes)));
      } else {
        await api.wsRepeaterSend(tab.connId, frame, frame === 'text' ? (tab.payload ?? '') : '');
      }
    } catch (e) {
      tab.error = String(e?.message ?? e);
      // The socket is gone: say so on the tab rather than leaving a dead Send button.
      if (/not open|closed/i.test(String(e))) {
        tab.connId = null;
        tab.wsState = 'closed';
        tab.closedBy = 'server';
      }
    }
  }

  /** Close the tab's socket, with the tab's own close code unless one is given. */
  async closeWsTab(tab, code = null, reason = '') {
    if (!tab?.connId) return;
    const id = tab.connId;
    // Optimistic: the button must stop saying "open" the moment it is pressed, and the
    // backend forgets the socket whether or not the close frame reaches anyone.
    tab.connId = null;
    tab.wsState = 'closed';
    tab.closedBy = 'you';
    try {
      await api.wsRepeaterClose(id, Number(code ?? tab.closeCode ?? 1000) || 1000, reason);
    } catch (e) {
      tab.error = String(e?.message ?? e);
    }
  }

  closeRepeaterTab(id) {
    const rep = this.repeater;
    const i = rep.tabs.findIndex((t) => t.id === id);
    if (i === -1) return;
    // Closing the tab closes its socket: nothing else in the app can reach that
    // connection once the tab is gone, and it would otherwise keep recording frames
    // into a flow nobody is watching.
    if (rep.tabs[i].connId) api.wsRepeaterClose(rep.tabs[i].connId, 1000, 'tab closed').catch(() => {});
    // Tab ids get reused, so a closed tab's history must go with it.
    api.clearRepeaterHistory(id).catch(() => {});
    rep.tabs.splice(i, 1);
    if (!rep.tabs.length) rep.tabs.push(makeTab(1));
    if (rep.activeId === id) rep.activeId = (rep.tabs[i] ?? rep.tabs[i - 1]).id;
  }

  duplicateRepeaterTab(tab) {
    // A socket tab copies its address and the frame being composed, never the
    // connection: two tabs sharing one socket would record each other's frames.
    const ws = tab.kind === 'ws' ? { kind: 'ws', url: tab.url, payload: tab.payload, frameKind: tab.frameKind } : {};
    this.addRepeaterTab({ name: `${tab.name} copy`, group: tab.group, target: tab.target, raw: tab.raw, ...ws });
  }

  // ---- Intruder ----
  addIntruderTab(fields = {}) {
    const it = this.intruder;
    // Same rule as Repeater (see addRepeaterTab): seeding the first real attack fills the
    // untouched default tab in place instead of opening a second tab beside an empty one.
    // The "+" button passes no raw, so a deliberately blank tab is never consumed.
    if (fields.raw != null && it.tabs.length === 1 && isPristineIntruderTab(it.tabs[0])) {
      const t = it.tabs[0];
      api.clearIntruderResults(t.id).catch(() => {}); // the id is reused; drop stale results
      Object.assign(t, makeIntruderTab(t.id, fields));
      it.activeId = t.id;
      this.view = 'intruder';
      return;
    }
    const id = Math.max(0, ...it.tabs.map((t) => t.id)) + 1;
    it.tabs.push(makeIntruderTab(id, fields));
    it.activeId = id;
    this.view = 'intruder';
  }

  closeIntruderTab(id) {
    const it = this.intruder;
    const i = it.tabs.findIndex((t) => t.id === id);
    if (i === -1) return;
    it.tabs[i].running = false;
    api.clearIntruderResults(id).catch(() => {});
    it.tabs.splice(i, 1);
    if (!it.tabs.length) it.tabs.push(makeIntruderTab(1));
    if (it.activeId === id) it.activeId = (it.tabs[i] ?? it.tabs[i - 1]).id;
  }

  sendToIntruder({ target, raw }) {
    this.addIntruderTab({ target, raw });
  }

  /** Clone an Intruder attack tab (request, type and payload sets). */
  duplicateIntruderTab(tab) {
    this.addIntruderTab({
      name: `${tab.name} copy`,
      target: tab.target,
      raw: tab.raw,
      type: tab.type,
      sets: JSON.parse(JSON.stringify(tab.sets ?? [])),
      concurrency: tab.concurrency,
      delayMs: tab.delayMs,
    });
  }

  stopAttack(tab) {
    tab.running = false;
  }

  // ---- Organizer: collections of saved requests (per project) ----
  // The backend owns it (src-tauri/src/organizer.rs), so UI and MCP edits can't overwrite
  // each other: every edit goes through #organizerOp and comes back as the new state,
  // and edits made over MCP arrive as an `organizer` event. `rev` orders the states so a
  // late, older one is never shown. `viewId` (the collection on screen) is UI-only.
  #organizerRev = -1;

  /** Show a backend state, unless it is older than the one already shown. */
  #applyOrganizer(state) {
    if (!state || (state.rev ?? 0) < this.#organizerRev) return;
    this.#organizerRev = state.rev ?? 0;
    const collections = Array.isArray(state.collections) ? state.collections : [];
    const has = (id) => id != null && collections.some((c) => c.id === id);
    this.organizer.collections = collections;
    this.organizer.activeId = has(state.activeId) ? state.activeId : null;
    if (!has(this.organizer.viewId)) this.organizer.viewId = this.organizer.activeId ?? collections[0]?.id ?? null;
  }

  /** Run one edit on the backend and show the result; null when it failed. */
  async #organizerOp(action) {
    try {
      const r = await api.organizerOp(action);
      this.#applyOrganizer(r?.state);
      return r;
    } catch (e) {
      this.#notify(`Organizer: ${e}`, true);
      return null;
    }
  }

  /** An edit made elsewhere (MCP): fetch it, unless that revision is already shown. */
  async #onOrganizerChanged(payload) {
    if ((payload?.rev ?? Infinity) <= this.#organizerRev) return;
    this.#applyOrganizer(await api.organizerState().catch(() => null));
  }

  async #loadOrganizer() {
    // Each project counts its own revisions.
    this.#organizerRev = -1;
    this.organizer.viewId = null;
    this.#applyOrganizer((await api.organizerState().catch(() => null)) ?? { rev: 0, collections: [], activeId: null });
    // Older projects kept the notes inside the organizer blob; newer ones under their own key.
    const savedNotes = await api.getSetting(ORGANIZER_NOTES_SETTING).catch(() => null);
    const legacy = Array.isArray(savedNotes) ? null : (await api.getSetting(ORGANIZER_SETTING).catch(() => null))?.notes;
    const rawNotes = Array.isArray(savedNotes) ? savedNotes : Array.isArray(legacy) ? legacy : [];
    this.organizer.notes = rawNotes.map((n) => ({
      id: n.id ?? `note-${++organizerSeq}`,
      title: n.title ?? '',
      body: n.body ?? '',
      createdAt: n.createdAt ?? n.updatedAt ?? Date.now(),
      updatedAt: n.updatedAt ?? Date.now(),
    }));
    // Move legacy notes to their own key right away, so no later load depends on the old place.
    if (Array.isArray(legacy) && legacy.length) await this.#flushNotes(true);
  }

  /** Create a collection and show it; it becomes the save target when none is active. */
  async addCollection(name = 'Collection') {
    const r = await this.#organizerOp({ op: 'createCollection', name: String(name) });
    if (r?.collectionId) this.organizer.viewId = r.collectionId;
    return r?.collectionId ?? null;
  }
  renameCollection(id, name) {
    return this.#organizerOp({ op: 'renameCollection', id, name: String(name) });
  }
  removeCollection(id) {
    return this.#organizerOp({ op: 'deleteCollection', id });
  }
  /** Show a collection (UI only; where saves go is unchanged). */
  viewCollection(id) {
    this.organizer.viewId = id;
  }
  /** Make `id` the collection "Save to Organizer" writes into (null = none active). */
  async setActiveCollection(id) {
    if (!(await this.#organizerOp({ op: 'setActive', id: id ?? null }))) return;
    const col = this.organizer.collections.find((c) => c.id === id);
    this.#notify(col ? `"${col.name}" is now the active collection` : 'No active collection');
  }

  /** Save `item` ({ name, target, request, response, status, label, note, color, source })
   *  into `collection` (an id or a name), else the active collection, else "Saved". */
  async saveRequestToCollection(item, collection = null, quiet = false) {
    const r = await this.#organizerOp({ op: 'save', collection, item });
    if (!r) return null;
    if (!quiet) {
      const col = this.organizer.collections.find((c) => c.id === r.collectionId);
      this.#notify(`Saved to "${col?.name ?? 'collection'}"`);
    }
    return r.itemId;
  }
  removeSavedRequest(itemId) {
    return this.#organizerOp({ op: 'remove', itemId });
  }
  /** Edit a saved request's label / note / colour. */
  updateSavedRequest(itemId, patch) {
    return this.#organizerOp({ op: 'update', itemId, ...patch });
  }
  /** Move a saved request into another collection (appended at its end). */
  async moveSavedRequest(itemId, toId) {
    if (!(await this.#organizerOp({ op: 'move', itemId, to: toId }))) return;
    const to = this.organizer.collections.find((c) => c.id === toId);
    this.#notify(`Moved to "${to?.name ?? 'collection'}"`);
  }
  /** Replay a saved request in a new Repeater / Intruder tab. Seed the editable
   *  plaintext form so encode_* re-encrypts on send: the decoded view for a History
   *  save (requestExtension), or the typed request for a Repeater / Intruder save
   *  (requestOriginal), falling back to the wire request. */
  sendSavedToRepeater(item) {
    this.addRepeaterTab({ name: item.name || item.host, target: item.target, raw: savedEditableRequest(item) });
  }
  sendSavedToIntruder(item) {
    this.addIntruderTab({ name: item.name || item.host, target: item.target, raw: savedEditableRequest(item) });
  }

  /** Save the right-clicked History flow into the Organizer (request + response).
   *  Keeps the extension / original variants so the saved detail shows the same
   *  Wire / Extension / Original switcher History does.
   *
   *  Deliberately the capped VIEW of each message, unlike every Send/Copy action: the
   *  organizer is a single blob rewritten on every edit, so embedding megabyte bodies
   *  would make each later write worse, and the flow id is the authoritative pointer.
   *  The truncation note is saved with it on purpose - it is how the pane tells a
   *  reader the body goes on - and `savedEditableRequest` drops it again before
   *  anything replays the record. */
  async saveFlowToOrganizer(id, collectionId) {
    const detail = await api.getFlow(id);
    if (!detail) return;
    const { scheme, host, path, status, color, note } = detail.summary;
    const v = detail.variants ?? {};
    const messages = await this.#savedWsFrames(id, status);
    return this.saveRequestToCollection(
      {
        name: `${host}${path ?? ''}`,
        target: `${scheme}://${host}`,
        request: detail.requestRaw,
        response: detail.responseRaw,
        requestOriginal: v.reqOriginal ?? '',
        requestExtension: v.reqExtension ?? '',
        responseOriginal: v.resOriginal ?? '',
        responseExtension: v.resExtension ?? '',
        status: status || null,
        // A socket's content is everything after the handshake, so without this the
        // saved record of a WebSocket is a 101 and nothing else.
        ...(messages ? { messages } : {}),
        // Kept with the record so it still answers "how slow, how big" after History
        // is cleared or the flow is gone. Only when there was a response to measure.
        durationMs: status ? detail.summary.durationMs : null,
        length: status ? detail.summary.length : null,
        color,
        note,
        source: 'history',
      },
      collectionId,
    );
  }
  /** A WebSocket flow's frames, shaped for an Organizer record, or null for anything
   *  else. 101 is the marker: it is the only status a socket's handshake answers. */
  async #savedWsFrames(flowId, status) {
    if (Number(status) !== 101) return null;
    const all = await api.wsMessages(flowId).catch(() => []);
    if (!Array.isArray(all) || !all.length) return null;
    const items = [];
    let budget = WS_SAVE_BYTES;
    for (const m of all.slice(0, WS_SAVE_FRAMES)) {
      if (budget <= 0) break;
      const whole = typeof m.text === 'string' ? m.text : '';
      const text = whole.slice(0, Math.min(WS_SAVE_TEXT, budget));
      budget -= text.length;
      items.push({
        id: m.id,
        ts: m.ts,
        direction: m.direction,
        opcode: m.opcode,
        // `length` stays the real payload size even when the text above was cut, so a
        // saved frame never claims to be smaller than it was.
        length: m.length,
        text,
      });
    }
    return { total: all.length, items };
  }

  saveRepeaterToOrganizer(tab, collectionId) {
    return this.saveRequestToCollection(
      { ...repeaterSaveFields(tab), note: tab.note ?? '', source: 'repeater' },
      collectionId,
    );
  }
  saveIntruderToOrganizer(tab, collectionId) {
    return this.saveRequestToCollection({ name: tab.name, target: tab.target, request: tab.raw, response: '', source: 'intruder' }, collectionId);
  }
  /** Save one Intruder result (the request actually sent + its response); the payload
   *  becomes the label. Marked `intruder(each)` so a per-result save is distinct from
   *  saving the template. Rows of a large run may not keep their raw: fall back to the
   *  template without its markers. */
  saveIntruderResultToOrganizer(tab, r, collectionId) {
    return this.saveRequestToCollection(intruderResultSaveFields(tab, r), collectionId);
  }
  /** Save the whole attack as ONE Organizer record. Opening it shows the run as a table
   *  (like Intruder's own results list); picking a row drives the request/response panes.
   *  Its note says which Intruder tab the run came from. (Use saveIntruderRunToCollection
   *  for one separate record per result.) */
  async saveAllIntruderResultsToOrganizer(tab, collectionId) {
    const n = tab.results.length;
    if (!n) return null;
    const rows = intruderRunRows(tab);
    // The record's own request/response are the first row's, so the Organizer table
    // still derives a real method/host/path and a non-table viewer shows something.
    const first = rows[0] ?? {};
    return this.saveRequestToCollection(
      {
        name: `${tab.name} (${n} result${n === 1 ? '' : 's'})`,
        target: tab.target,
        request: first.request ?? '',
        requestOriginal: first.requestOriginal ?? '',
        response: first.response ?? '',
        responseExtension: first.responseExtension ?? '',
        // The record's own request/response are the first row's, so its numbers are too.
        // Every row keeps its own in `results`.
        durationMs: first.error ? null : first.timeMs ?? null,
        length: first.error ? null : first.length ?? null,
        results: rows,
        status: tab.results.find((r) => r.status)?.status ?? null,
        label: `${n} result${n === 1 ? '' : 's'}`,
        note: `Saved from Intruder tab "${tab.name}" - ${n} result${n === 1 ? '' : 's'} (${tab.type}) against ${tab.target}.`,
        source: 'intruder(all)',
      },
      collectionId ?? null,
    );
  }

  /** Put every result of this run into its OWN new collection, named after the Intruder
   *  tab ("<tab> intruder"). The collection is not forced active, and it stays linked to
   *  the tab so renaming the tab renames it. Returns the collection id. */
  async saveIntruderRunToCollection(tab) {
    const n = tab.results.length;
    if (!n) return null;
    const name = intruderCollectionName(tab);
    const colId = await this.addCollection(name);
    if (!colId) return null;
    for (const r of tab.results) await this.saveRequestToCollection(intruderResultSaveFields(tab, r), colId, true);
    tab.collectionId = colId;
    this.#notify(`Saved ${n} result${n === 1 ? '' : 's'} to a new collection "${name}"`);
    return colId;
  }

  /** Rename an Intruder tab; a collection created from this tab follows the new name. */
  renameIntruderTab(tab, name) {
    const next = String(name ?? '').trim();
    if (!next || next === tab.name) return;
    tab.name = next;
    if (tab.collectionId && this.organizer.collections.some((c) => c.id === tab.collectionId)) {
      this.renameCollection(tab.collectionId, intruderCollectionName(tab));
    }
  }

  // ---- Notes (Organizer > Notes) ----
  // Edits update the list live; the write to the project is debounced while typing and
  // flushed on project save / switch / close / unload. Add, duplicate and delete write now.
  #notesTimer = null;
  #saveNotesSoon() {
    clearTimeout(this.#notesTimer);
    this.#notesTimer = setTimeout(() => this.#flushNotes(), 400);
  }
  /** Write pending note edits (or all notes when `force`). */
  async #flushNotes(force = false) {
    if (!force && this.#notesTimer == null) return;
    clearTimeout(this.#notesTimer);
    this.#notesTimer = null;
    await api.setSetting(ORGANIZER_NOTES_SETTING, this.organizer.notes).catch(() => {});
  }
  addNote() {
    const now = Date.now();
    const id = `note-${now}-${++organizerSeq}`;
    this.organizer.notes = [{ id, title: '', body: '', createdAt: now, updatedAt: now }, ...this.organizer.notes];
    this.#flushNotes(true);
    return id;
  }
  updateNote(id, patch) {
    this.organizer.notes = this.organizer.notes.map((n) => (n.id === id ? { ...n, ...patch, updatedAt: Date.now() } : n));
    this.#saveNotesSoon();
  }
  duplicateNote(id) {
    const src = this.organizer.notes.find((n) => n.id === id);
    if (!src) return null;
    const now = Date.now();
    const copy = { id: `note-${now}-${++organizerSeq}`, title: src.title ? `${src.title} (copy)` : '', body: src.body, createdAt: now, updatedAt: now };
    this.organizer.notes = [copy, ...this.organizer.notes];
    this.#flushNotes(true);
    return copy.id;
  }
  removeNote(id) {
    this.organizer.notes = this.organizer.notes.filter((n) => n.id !== id);
    this.#flushNotes(true);
  }

  // ---- Vault (credentials, PLAINTEXT by design; UI lives in Settings > Vault) ----
  // Edits show immediately; the write to the project is debounced while typing and
  // flushed on project save / switch / close / unload. Add, duplicate and delete write now.
  #vaultTimer = null;
  #saveVaultSoon() {
    clearTimeout(this.#vaultTimer);
    this.#vaultTimer = setTimeout(() => this.#flushVault(), 400);
  }
  /** Write pending vault edits (or the whole vault when `force`). */
  async #flushVault(force = false) {
    if (!force && this.#vaultTimer == null) return;
    clearTimeout(this.#vaultTimer);
    this.#vaultTimer = null;
    await api.setSetting(VAULT_SETTING, { entries: this.vault.entries }).catch(() => {});
  }
  async #loadVault() {
    const s = await api.getSetting(VAULT_SETTING).catch(() => null);
    let migrated = false;
    const entries = (Array.isArray(s?.entries) ? s.entries : []).map((e) => {
      const r = normalizeEntry(e);
      migrated ||= r.migrated;
      return r.entry;
    });
    this.vault = { entries };
    // Write the current shape right away: the MCP server and later loads read it.
    if (migrated) await this.#flushVault(true);
  }
  /** A new credential with the fields of a template (login, email, apikey, token, blank). */
  addVaultEntry(template = 'login') {
    const now = Date.now();
    const id = `vault-${now}-${++organizerSeq}`;
    this.vault.entries = [...this.vault.entries, { id, label: '', role: '', note: '', fields: templateFields(template), createdAt: now, updatedAt: now }];
    this.#flushVault(true);
    return id;
  }
  /** Edit an entry's label / role / note. */
  updateVaultEntry(id, patch) {
    this.vault.entries = this.vault.entries.map((e) => (e.id === id ? { ...e, ...patch, updatedAt: Date.now() } : e));
    this.#saveVaultSoon();
  }
  duplicateVaultEntry(id) {
    const src = this.vault.entries.find((e) => e.id === id);
    if (!src) return null;
    const now = Date.now();
    const copy = { ...src, id: `vault-${now}-${++organizerSeq}`, label: src.label ? `${src.label} (copy)` : '', fields: cloneFields(src.fields), createdAt: now, updatedAt: now };
    this.vault.entries = [...this.vault.entries, copy];
    this.#flushVault(true);
    return copy.id;
  }
  removeVaultEntry(id) {
    this.vault.entries = this.vault.entries.filter((e) => e.id !== id);
    this.#flushVault(true);
  }
  // Field edits: typing is debounced, structural changes are written right away.
  #editFields(id, change, soon = false) {
    this.vault.entries = this.vault.entries.map((e) => (e.id === id ? { ...e, fields: change(e.fields), updatedAt: Date.now() } : e));
    if (soon) this.#saveVaultSoon();
    else this.#flushVault(true);
  }
  /** Add a field of `kind`; returns its id. */
  addVaultField(id, kind) {
    const field = newField(kind);
    this.#editFields(id, (fields) => [...fields, field]);
    return field.id;
  }
  /** Edit a field's value or name (debounced, as it is typed). */
  updateVaultField(id, fieldId, patch) {
    this.#editFields(id, (fields) => fields.map((f) => (f.id === fieldId ? { ...f, ...patch } : f)), true);
  }
  /** Turn masking on/off for one field. */
  setVaultFieldSecret(id, fieldId, secret) {
    this.#editFields(id, (fields) => fields.map((f) => (f.id === fieldId ? { ...f, secret: !!secret } : f)));
  }
  /** Change a field's kind (and its secrecy); a name still at the old default follows. */
  setVaultFieldKind(id, fieldId, kind) {
    const k = kindInfo(kind);
    this.#editFields(id, (fields) =>
      fields.map((f) => (f.id === fieldId ? { ...f, kind: k.kind, secret: k.secret, name: f.name === kindInfo(f.kind).name ? k.name : f.name } : f)),
    );
  }
  moveVaultField(id, fieldId, delta) {
    this.#editFields(id, (fields) => {
      const i = fields.findIndex((f) => f.id === fieldId);
      const j = i + delta;
      if (i < 0 || j < 0 || j >= fields.length) return fields;
      const next = [...fields];
      [next[i], next[j]] = [next[j], next[i]];
      return next;
    });
  }
  removeVaultField(id, fieldId) {
    this.#editFields(id, (fields) => fields.filter((f) => f.id !== fieldId));
  }

  // ---- Python extensions ----
  async #loadExtensions() {
    try {
      this.#applyExtStatus(await api.extensionsStatus());
    } catch {
      /* leave defaults */
    }
  }
  #applyExtStatus(s) {
    if (!s) return;
    this.extensions = {
      ...this.extensions,
      enabled: !!s.enabled,
      held: !!s.held,
      python: s.python ?? '',
      venv: s.venv ?? '',
      venvReady: !!s.venvReady,
      list: s.extensions ?? [],
    };
  }
  #extSpecs() {
    return this.extensions.list.map((e) => ({
      id: e.id,
      name: e.name,
      path: e.path,
      enabled: e.enabled,
      scope: e.scope ?? 'all',
      requirements: e.requirements ?? [],
    }));
  }
  async #pushExtensions(specs) {
    this.#applyExtStatus(await api.setExtensions(specs));
  }
  async addExtension({ name, path }) {
    if (!path) return;
    const id = `ext-${Date.now().toString(36)}`;
    const spec = { id, name: name || path.split(/[\\/]/).pop(), path, enabled: true, scope: 'all', requirements: [] };
    await this.#pushExtensions([...this.#extSpecs(), spec]);
  }
  async removeExtension(id) {
    await this.#pushExtensions(this.#extSpecs().filter((e) => e.id !== id));
  }
  async toggleExtension(id) {
    await this.#pushExtensions(this.#extSpecs().map((e) => (e.id === id ? { ...e, enabled: !e.enabled } : e)));
  }
  async setExtensionScope(id, scope) {
    await this.#pushExtensions(this.#extSpecs().map((e) => (e.id === id ? { ...e, scope } : e)));
  }
  /** Whether a scope string covers a given surface ("proxy"|"interceptor"|"repeater"). */
  extensionSurfaceOn(scope, surface) {
    return extScopeSet(scope).has(surface);
  }
  /** True when at least one enabled extension would actually run on this surface, so a
   *  "raw mode" toggle is only offered where it changes anything. */
  extActiveOn(surface) {
    const x = this.extensions;
    return !!x.enabled && x.list.some((e) => e.enabled && extScopeSet(e.scope).has(surface));
  }
  /** Toggle one surface in an extension's scope set (keeps at least one surface on). */
  async toggleExtensionSurface(id, surface) {
    await this.#pushExtensions(
      this.#extSpecs().map((e) => {
        if (e.id !== id) return e;
        const set = extScopeSet(e.scope);
        if (set.has(surface)) {
          if (set.size <= 1) return e; // never leave an extension with no surface
          set.delete(surface);
        } else {
          set.add(surface);
        }
        return { ...e, scope: extScopeString(set) };
      }),
    );
  }
  async setExtensionsEnabled(on) {
    this.#applyExtStatus(await api.setExtensionsEnabled(on));
  }

  /** Ask whether the open project's extensions may run, and apply the answer.
   *
   *  Nothing has been started by the time this is called: `load_extensions_into` loads a
   *  project's extension set HELD. An extension travels inside the project file, its
   *  source and its ticked flag together, so honouring that flag on open would mean that
   *  opening a file somebody sent you runs their Python on this machine, with no prompt
   *  and no second click. A prompt that appeared after the script had already run would
   *  be theatre.
   *
   *  Yes starts them exactly as the project saved them. No unticks every one, which is
   *  written into the working copy straight away and into the `.ngintip` on the next
   *  save; until that save the same file asks again, which is the safe way round.
   *
   *  No is the default: Escape, Enter and a click outside all mean No (see
   *  ConfirmDialog). */
  async askExtensionConsent() {
    // Never over the project chooser. Until a project has been picked, which of its
    // scripts may run is a question about nothing, and the dialog lands on top of the
    // screen the operator is trying to use; App.svelte holds the update dialog back for
    // the same reason. Guarded here rather than at each caller, so a path added later
    // cannot reintroduce it.
    if (this.chooser) return;
    if (!this.extensions.held) return;
    const armed = this.extensions.list.filter((e) => e.enabled);
    if (!armed.length) return;
    const n = armed.length;
    const ok = await this.confirm({
      // The sheet layout, not the plain alert: this is a decision about named code, so
      // the names and where each one came from are the body of it, not a footnote.
      kind: 'consent',
      eyebrow: 'Runs with your permissions',
      title: n === 1 ? 'Run the extension this project carries?' : `Run the ${n} extensions this project carries?`,
      message:
        'An extension can be harmful if it is not your own. They are Python, saved inside the project file, so one that came in a project somebody else made runs here with your permissions.',
      items: armed.map((e) => {
        const came = extensionCameWithProject(e);
        return {
          label: e.name,
          note: extensionOrigin(e),
          tag: came ? 'in the project' : 'on this machine',
          flag: came,
        };
      }),
      // Beside the buttons, because that is where it is read: the thing people want to
      // know at the moment of answering is whether anything has happened yet.
      foot: 'Nothing has been started yet. No is the default.',
      yes: n === 1 ? 'Yes, run it' : `Yes, run all ${n}`,
      no: 'No, leave off',
      // Caution, not the red of a delete. Until a per-install allowlist lands this asks
      // every time you open your own project, and a dialog that shouts about something
      // that cost nothing is one people learn to click through. The red is spent on the
      // rows whose code is not on this machine, which is the part that is not always true.
      danger: false,
    });
    await this.#answerExtensionConsent(ok);
  }

  /** Apply a consent answer. Shared by the prompt on open and by the banner in the
   *  Extensions pane, so the decision is reachable after the prompt has gone. */
  async #answerExtensionConsent(ok) {
    const armed = this.extensions.list.filter((e) => e.enabled);
    const n = armed.length;
    try {
      this.#applyExtStatus(ok ? await api.approveExtensions() : await api.declineExtensions());
    } catch (e) {
      this.#notify(String(e), true);
      return;
    }
    if (ok) this.#notify(n === 1 ? `Started ${armed[0].name}` : `Started ${n} extensions`);
    else this.#notify(`Left off and unticked. Read ${n === 1 ? 'it' : 'them'} in Extensions, then tick to run.`);
  }

  /** The Extensions pane banner: allow the held set. */
  approveExtensionsHeld() {
    return this.#answerExtensionConsent(true);
  }

  /** The Extensions pane banner: refuse it, unticking every one. */
  declineExtensionsHeld() {
    return this.#answerExtensionConsent(false);
  }
  async setPythonPath(path) {
    this.#applyExtStatus(await api.setPythonPath(path ?? ''));
  }
  async detectExtensionPython() {
    const p = await api.detectPython();
    if (p) await this.setPythonPath(p);
    else this.#notify('No python3 / python found on PATH. Set the path manually.', true);
  }
  async setVenvPath(path) {
    this.#applyExtStatus(await api.setExtensionVenvPath(path ?? ''));
  }
  async testExtension(id, phase, raw) {
    return await api.testExtension(id, phase, raw);
  }
  async extensionTemplate() {
    return await api.extensionTemplate();
  }
  async listExtensionPackages() {
    try {
      return await api.extensionPackages();
    } catch {
      return [];
    }
  }
  async installExtensionPackage(packages) {
    this.extensions = { ...this.extensions, busy: true };
    try {
      const log = await api.installExtensionPackage(packages);
      this.extensions = { ...this.extensions, log };
      this.#notify('Package installed');
      await this.#loadExtensions();
      return true;
    } catch (e) {
      this.extensions = { ...this.extensions, log: String(e) };
      this.#notify(String(e), true);
      return false;
    } finally {
      this.extensions = { ...this.extensions, busy: false };
    }
  }
  async setupExtensionVenv() {
    this.extensions = { ...this.extensions, busy: true };
    try {
      const log = await api.setupExtensionVenv();
      this.extensions = { ...this.extensions, log };
      this.#notify('Extension venv is ready');
      await this.#loadExtensions();
    } catch (e) {
      this.extensions = { ...this.extensions, log: String(e) };
      this.#notify(String(e), true);
    } finally {
      this.extensions = { ...this.extensions, busy: false };
    }
  }

  async startAttack(tab) {
    if (tab.running) return;
    // `gen` below is the generated request list; this is the project generation.
    const projectGen = this.#projectGen;
    const gen = generate(tab.raw, tab.type, tab.sets);
    if (gen.error) {
      tab.error = gen.error;
      return;
    }
    tab.error = gen.truncated ? `Capped at ${MAX_REQUESTS} requests` : '';
    const { requests } = gen;
    tab.total = requests.length;
    tab.sent = 0;
    tab.selected = null;
    tab.results = [];
    tab.running = true;

    const results = new Array(requests.length);
    let cursor = 0;
    let filled = 0;
    const flush = () => (tab.results = results.slice(0, filled).filter(Boolean));

    // Shared by every worker, so the throttle is a limit on the attack and not on each
    // thread. Read live, so the delay can be raised while the attack is running.
    const waitForTurn = pacer(() => tab.delayMs);

    const worker = async () => {
      while (tab.running) {
        const i = cursor++;
        if (i >= requests.length) break;
        const req = requests[i];
        const wait = waitForTurn();
        if (wait > 0) await new Promise((r) => setTimeout(r, wait));
        // Stop may have been pressed while this request was waiting its turn, and a
        // throttled attack can sit here for a while.
        if (!tab.running) break;
        const started = performance.now();
        let row;
        try {
          // intruder_send applies intruder-scope extensions; request_final (sent on the
          // wire) and response_original (as it arrived) come back so a saved result keeps
          // its Wire / Original / Extension views.
          const res = await api.intruderSend(tab.target, req.request, !!tab.rawMode);
          const keep = i < KEEP_RESPONSES;
          row = {
            n: i + 1,
            payloads: req.payloads,
            status: res.status,
            length: res.length,
            timeMs: res.durationMs ?? Math.round(performance.now() - started),
            error: null,
            requestRaw: keep ? req.request.slice(0, RESPONSE_CAP) : null,
            responseRaw: keep ? (res.responseRaw ?? '').slice(0, RESPONSE_CAP) : null,
            requestFinal: keep && res.requestFinal ? res.requestFinal.slice(0, RESPONSE_CAP) : null,
            responseOriginal: keep && res.responseOriginal ? res.responseOriginal.slice(0, RESPONSE_CAP) : null,
          };
        } catch (e) {
          row = {
            n: i + 1,
            payloads: req.payloads,
            status: 0,
            length: 0,
            timeMs: Math.round(performance.now() - started),
            error: String(e),
            requestRaw: i < KEEP_RESPONSES ? req.request.slice(0, RESPONSE_CAP) : null,
            responseRaw: null,
            requestFinal: null,
            responseOriginal: null,
          };
        }
        results[i] = row;
        filled = Math.max(filled, i + 1);
        tab.sent++;
        // Throttle reactive updates.
        if (tab.sent % 25 === 0) flush();
      }
    };

    const pool = Math.max(1, Math.min(tab.concurrency || 1, requests.length));
    await Promise.all(Array.from({ length: pool }, worker));
    flush();
    tab.running = false;
    tab.resultsLoaded = true;
    // Discard rather than save when the project moved: these results belong to the
    // engagement this attack was started in, and that project's file is no longer open.
    if (projectGen !== this.#projectGen) {
      this.#notify('Attack stopped: another project was opened; its results were not saved', true);
      return;
    }
    // Keep the run with the project, request and response included. Written once at the
    // end rather than per row: a 5,000-request attack would otherwise mean 5,000 writes
    // competing with capture for the same connection.
    await api.intruderSaveResults(tab.id, tab.results).catch((e) => this.#notify(`Failed to save attack results: ${e}`, true));
  }

  /** Results of this tab's last attack, loaded the first time the tab is shown. */
  async loadIntruderResults(tab) {
    if (tab.resultsLoaded || tab.running) return;
    tab.resultsLoaded = true;
    // `?? []` as well as the catch: a backend that answers with null is not a rejection.
    const rows = (await api.intruderResults(tab.id).catch(() => null)) ?? [];
    // Only adopt them if the tab has nothing of its own: a run started while this was
    // in flight is the newer truth.
    if (!tab.running && !tab.results.length && rows.length) {
      tab.results = rows;
      tab.total = rows.length;
      tab.sent = rows.length;
    }
  }

  /**
   * Fill in one stored row's request and response, which the list deliberately omits.
   *
   * A run can be thousands of rows and the table only shows number, status, length, time
   * and payload, so the bodies are fetched when a row is actually opened. Rows from the
   * run still in memory already carry theirs and are left alone.
   */
  async loadIntruderResult(tab, n) {
    const row = tab.results.find((r) => r.n === n);
    // A row read back from the project carries EMPTY STRINGS where the bodies go, because
    // the list read omits them deliberately. So "already has its bodies" means a
    // non-empty string, not merely a non-null one: `'' != null` is true, and testing for
    // null alone meant a stored row was never fetched and always showed the
    // "not kept for this row" placeholder.
    if (!row || row.bodyLoaded || row.requestRaw || row.responseRaw) return;
    const full = await api.intruderResult(tab.id, n).catch(() => null);
    if (!full) return;
    Object.assign(row, {
      requestRaw: full.requestRaw || null,
      responseRaw: full.responseRaw || null,
      requestFinal: full.requestFinal || null,
      responseOriginal: full.responseOriginal || null,
      bodyLoaded: true,
    });
  }


  // Per-tab so switching tabs mid-flight doesn't mix up responses.
  async sendRepeater(tab) {
    // A socket tab has no request: whatever asked for a send (the shortcut, a menu)
    // means the frame in the composer.
    if (tab.kind === 'ws') return this.sendWsFrame(tab);
    // ws:// is not an address the HTTP client can dial, and the error it returns
    // ("unsupported scheme ws") names the symptom rather than the way out.
    if (isSocketUrl(tab.target)) {
      tab.response = null;
      tab.error = 'ws:// and wss:// are sockets, not requests. Use "Open as socket" in the toolbar to open this address as one.';
      return;
    }
    if (tab.sending) return;
    tab.sending = true;
    tab.error = null;
    await this.loadRepeaterHistory(tab);
    const lastId = tab.history.at(-1)?.id;
    try {
      tab.response = await api.sendRaw(tab.target, tab.raw, tab.id, !!tab.rawMode);
    } catch (e) {
      tab.response = null;
      // A user-initiated cancel isn't an error; show a quiet note instead.
      tab.error = /cancel/i.test(String(e)) ? null : String(e);
    } finally {
      tab.sending = false;
    }
    // The send is recorded in history, but stay in live editing mode so the
    // request stays directly editable (use < to review past sends).
    tab.history = await api.repeaterHistory(tab.id).catch(() => tab.history);
    if (tab.history.at(-1)?.id !== lastId) {
      tab.pos = null;
      tab.draft = null;
    }
  }

  /** Cancel a slow in-flight send for this Repeater tab. */
  async cancelRepeater(tab) {
    if (!tab?.sending) return;
    await api.cancelSend(tab.id).catch(() => {});
  }

  /**
   * Send every tab in a Repeater group. `mode`:
   *  - 'sequential': one after another (each waits for the previous)
   *  - 'parallel': all at once (concurrent, like multi-threaded)
   */
  async sendGroup(name, mode = 'sequential') {
    const g = name || '';
    const tabs = this.repeater.tabs.filter((t) => (t.group || '') === g && !t.sending);
    if (!tabs.length) return;
    if (mode === 'parallel') {
      await Promise.all(tabs.map((t) => this.sendRepeater(t)));
    } else {
      for (const t of tabs) await this.sendRepeater(t);
    }
    this.#notify(`Sent ${tabs.length} request${tabs.length === 1 ? '' : 's'} (${mode})`);
  }

  /** Open the redirect target of a held Intercept response as a new Repeater tab. */
  followHeldRedirect(item) {
    if (!item) return;
    const reqRaw = `${item.method} ${item.path} HTTP/1.1\nHost: ${item.host}\n\n`;
    const next = followRequest(reqRaw, item.raw ?? '', `${item.scheme}://${item.host}`);
    if (!next) {
      this.#notify('No redirect (3xx + Location) to follow', true);
      return;
    }
    this.addRepeaterTab({ name: `↳ ${next.status}`, target: next.target, raw: next.raw });
    this.view = 'repeater';
    this.#notify('Redirect target opened in Repeater');
  }

  /** Follow the redirect in a Repeater tab's last response and send it. */
  async followRedirect(tab) {
    const next = followRequest(tab.raw, tab.response?.responseRaw ?? '', tab.target);
    if (!next) {
      this.#notify('No redirect (3xx + Location) to follow', true);
      return;
    }
    tab.target = next.target;
    tab.raw = next.raw;
    tab.pos = null;
    tab.draft = null;
    await this.sendRepeater(tab);
  }

  async loadRepeaterHistory(tab) {
    if (tab.historyLoaded) return;
    tab.historyLoaded = true;
    tab.history = await api.repeaterHistory(tab.id).catch(() => []);
    // Show the latest response straight away (a reopened/saved project doesn't
    // persist the response, so without this the pane is blank until you click <).
    // Only when nothing is already shown this session (don't clobber a live send).
    if (tab.history.length && !tab.response && !tab.error && tab.pos === null) {
      const entry = tab.history[tab.history.length - 1];
      if (entry.error) {
        tab.error = entry.error;
        return;
      }
      tab.loadingEntry = true;
      try {
        const full = await api.repeaterEntry(entry.id);
        // Bail if the user sent/navigated meanwhile.
        if (full && tab.pos === null && !tab.response) {
          tab.response = {
            status: full.status,
            durationMs: full.durationMs,
            length: full.length,
            responseRaw: full.responseRaw,
            responseImage: null,
          };
        }
      } finally {
        tab.loadingEntry = false;
      }
    }
  }

  /** Show the previous (`step` -1) or next (+1) request sent from this tab. */
  async repeaterGo(tab, step) {
    const h = tab.history;
    const next = tab.pos === null ? (step < 0 ? h.length - 1 : h.length) : tab.pos + step;
    if (next < 0 || next > h.length) return;

    if (next === h.length) {
      // Past the newest entry: back to the edits set aside earlier.
      if (!tab.draft) return;
      Object.assign(tab, tab.draft, { draft: null, pos: null });
      return;
    }

    // Keep unsent edits reachable at the end of the history.
    const shown = h[tab.pos ?? h.length - 1];
    if (!shown || shown.raw !== tab.raw || shown.target !== tab.target) {
      tab.draft = { raw: tab.raw, target: tab.target, response: tab.response, error: tab.error };
    }

    const entry = h[next];
    tab.pos = next;
    tab.raw = entry.raw;
    tab.target = entry.target;
    tab.error = entry.error;
    tab.response = null;
    if (entry.error) return;
    tab.loadingEntry = true;
    try {
      const full = await api.repeaterEntry(entry.id);
      // Ignore if the user moved on meanwhile.
      if (full && tab.pos === next) {
        tab.response = {
          status: full.status,
          durationMs: full.durationMs,
          length: full.length,
          responseRaw: full.responseRaw,
          responseImage: null,
        };
      }
    } finally {
      tab.loadingEntry = false;
    }
  }

  /** Set a Repeater note. scope: 'tab' (the active tab), 'group' (every tab in the
   *  active tab's group), or 'all' (every tab). Notes persist with the project. */
  setRepeaterNote(text, scope = 'tab') {
    const active = this.repeater.tabs.find((t) => t.id === this.repeater.activeId);
    if (!active) return;
    const note = text ?? '';
    if (scope === 'all') {
      for (const t of this.repeater.tabs) t.note = note;
    } else if (scope === 'group') {
      const g = active.group || '';
      for (const t of this.repeater.tabs) if ((t.group || '') === g) t.note = note;
    } else {
      active.note = note;
    }
    this.saveRepeater();
  }

  /** How many tabs a note scope would write to (for the popup label). */
  repeaterNoteScopeCount(scope) {
    const active = this.repeater.tabs.find((t) => t.id === this.repeater.activeId);
    if (!active) return 0;
    if (scope === 'all') return this.repeater.tabs.length;
    if (scope === 'group') return this.repeater.tabs.filter((t) => (t.group || '') === (active.group || '')).length;
    return 1;
  }

  /** Save tabs to the project, debounced. Reads state synchronously so an $effect tracks it. */
  saveRepeater() {
    const json = JSON.stringify(repeaterSnapshot(this.repeater));
    if (json === this.#repeaterSaved) return;
    clearTimeout(this.#repeaterTimer);
    this.#repeaterTimer = setTimeout(() => this.#flushRepeater(), 400);
  }

  async #flushRepeater() {
    clearTimeout(this.#repeaterTimer);
    this.#repeaterTimer = null;
    const snapshot = repeaterSnapshot(this.repeater);
    const json = JSON.stringify(snapshot);
    if (json === this.#repeaterSaved) return;
    try {
      await api.setSetting(REPEATER_SETTING, snapshot);
      this.#repeaterSaved = json;
    } catch (e) {
      this.#notify(`Failed to save Repeater tabs: ${e}`, true);
    }
  }

  saveIntruder() {
    const json = JSON.stringify(intruderSnapshot(this.intruder));
    if (json === this.#intruderSaved) return;
    clearTimeout(this.#intruderTimer);
    this.#intruderTimer = setTimeout(() => this.#flushIntruder(), 400);
  }

  async #flushIntruder() {
    clearTimeout(this.#intruderTimer);
    this.#intruderTimer = null;
    const snapshot = intruderSnapshot(this.intruder);
    const json = JSON.stringify(snapshot);
    if (json === this.#intruderSaved) return;
    try {
      await api.setSetting(INTRUDER_SETTING, snapshot);
      this.#intruderSaved = json;
    } catch (e) {
      this.#notify(`Failed to save Intruder tabs: ${e}`, true);
    }
  }

  async #loadIntruder() {
    const saved = await api.getSetting(INTRUDER_SETTING).catch(() => null);
    const tabs = saved?.tabs?.length ? saved.tabs.map((t) => makeIntruderTab(t.id, t)) : [makeIntruderTab(1)];
    // Mutate in place: IntruderView holds a reference to this object.
    this.intruder.tabs = tabs;
    this.intruder.activeId = tabs.some((t) => t.id === saved?.activeId) ? saved.activeId : tabs[0].id;
    this.#intruderSaved = JSON.stringify(intruderSnapshot(this.intruder));
  }

  async #loadRepeater() {
    let saved = await api.getSetting(REPEATER_SETTING).catch(() => null);
    const legacy = !saved?.tabs?.length && takeLegacyRepeater();
    if (legacy?.tabs?.length) saved = legacy;
    const tabs = saved?.tabs?.length ? saved.tabs.map((t) => makeTab(t.id, t)) : [makeTab(1)];
    // Mutate in place: views hold a reference to this object.
    this.repeater.tabs = tabs;
    this.repeater.groupColors = saved?.groupColors ?? {};
    this.repeater.collapsedGroups = Array.isArray(saved?.collapsedGroups) ? saved.collapsedGroups : [];
    this.repeater.activeId = tabs.some((t) => t.id === saved?.activeId) ? saved.activeId : tabs[0].id;
    this.#repeaterSaved = legacy ? '' : JSON.stringify(repeaterSnapshot(this.repeater));
    if (legacy) await this.#flushRepeater();
  }

  // Load all per-project view settings (columns, hide filter, passive rules).
  /** The two patience settings, read back from the open project.
   *
   *  The badge threshold is the UI's alone, but the give-up deadline is the proxy's, so
   *  it has to be pushed to the backend here: opening another project must not leave the
   *  previous one's deadline running against this one's targets. */
  async #loadWaitSettings() {
    const seconds = (v, fallback) => (Number.isFinite(Number(v?.seconds)) ? Math.max(0, Math.round(Number(v.seconds))) : fallback);
    this.lateAfterSec = seconds(await api.getSetting(WAIT_LATE_SETTING).catch(() => null), LATE_AFTER_SEC);
    const giveUp = seconds(await api.getSetting(GIVE_UP_SETTING).catch(() => null), GIVE_UP_AFTER_SEC);
    this.giveUpAfterSec = giveUp;
    try {
      await api.setGiveUpAfter(giveUp);
    } catch (e) {
      this.#notify(`The response deadline could not be applied to the proxy: ${e}`, true);
    }
  }

  async #loadProjectSettings() {
    await this.#loadWaitSettings();
    await this.#loadHistoryColumns();
    await this.#loadHistorySort();
    await this.#loadHistoryHide();
    await this.#loadHistoryFilter();
    await this.#loadAutoSave();
    await this.#loadPassiveConfig();
    await this.#loadInterceptFilter();
    await this.#loadCdp();
    await this.#loadProfiles();
    await this.#loadOrganizer();
    await this.#loadOrganizerSort();
    await this.#loadVault();
    // Extensions are per-project: the backend loads the open project's set, so
    // refresh the UI list here too (runs on init, blankProject and switchProject).
    await this.#loadExtensions();
  }

  async #loadCdp() {
    const saved = await api.getSetting(BROWSER_CDP_SETTING).catch(() => null);
    const port = Number.isInteger(saved?.port) && saved.port > 0 && saved.port < 65536 ? saved.port : 9222;
    this.cdp = { enabled: saved?.enabled === true, port };
  }

  /** Enable/disable CDP and/or set its port for the launched browser (per project). */
  setCdp({ enabled, port } = {}) {
    const next = {
      enabled: enabled === undefined ? this.cdp.enabled : !!enabled,
      port: port === undefined ? this.cdp.port : Math.min(65535, Math.max(1, Math.trunc(port) || 9222)),
    };
    this.cdp = next;
    api.setSetting(BROWSER_CDP_SETTING, next).catch(() => {});
  }

  // ---- Browser profiles (per project) ----
  async #loadProfiles() {
    const s = await api.getSetting(BROWSER_PROFILES_SETTING).catch(() => null);
    this.profiles = {
      persist: s?.persist === true,
      multi: s?.multi === true,
      list: Array.isArray(s?.list) ? s.list.filter((n) => typeof n === 'string') : [],
    };
  }
  setProfiles(patch) {
    this.profiles = { ...this.profiles, ...patch };
    api.setSetting(BROWSER_PROFILES_SETTING, this.profiles).catch(() => {});
  }
  addProfile() {
    const n = this.profiles.list.length + 1;
    this.setProfiles({ list: [...this.profiles.list, `profile ${n}`] });
  }
  renameProfile(i, name) { this.setProfiles({ list: this.profiles.list.map((p, j) => (j === i ? name : p)) }); }
  removeProfile(i) { this.setProfiles({ list: this.profiles.list.filter((_, j) => j !== i) }); }
  /** Launch a browser on a specific named profile (from the Browser settings). */
  spawnBrowserProfile(name) { return this.openPentestBrowser(undefined, name || 'default'); }

  // ---- Auto-save (per project) ----
  async #loadAutoSave() {
    const saved = await api.getSetting(AUTOSAVE_SETTING).catch(() => null);
    if (saved && typeof saved === 'object') {
      // The project has its own config: respect it exactly.
      const interval = Number(saved.interval);
      this.autoSave = {
        enabled: saved.enabled === true,
        interval: Number.isFinite(interval) && interval >= 5 ? Math.round(interval) : 3600,
      };
    } else {
      // No config in this project yet: default to on, every hour.
      this.autoSave = { enabled: true, interval: 3600 };
    }
    this.#restartAutoSave();
  }

  /** Enable/disable auto-save or change its interval; persisted with the project. */
  setAutoSave({ enabled, interval } = {}) {
    const next = {
      enabled: enabled ?? this.autoSave.enabled,
      interval: Math.max(5, Math.round(Number(interval ?? this.autoSave.interval) || 3600)),
    };
    this.autoSave = next;
    api.setSetting(AUTOSAVE_SETTING, next).catch(() => {});
    this.#restartAutoSave();
  }

  #restartAutoSave() {
    clearTimeout(this.#autoSaveTimer);
    this.#autoSaveTimer = null;
    if (!this.autoSave.enabled) return;
    // One-shot timer, re-armed after every save (see #runSave), so the next auto-save is
    // always measured from the LAST save - a manual save at minute 55 pushes the next
    // auto-save to minute 115, instead of a redundant one firing 5 minutes later.
    // Re-arming a timer is O(1), so there is no performance cost to this.
    this.#autoSaveTimer = setTimeout(() => this.#autoSaveTick(), this.autoSave.interval * 1000);
  }

  async #autoSaveTick() {
    // The project was closed; a fresh open re-arms auto-save, so just stop here.
    if (this.chooser) return;
    // Can't save right now (no file yet, or a save is already running): don't pop a
    // Save-as dialog on a tick - just check again after another interval.
    if (!this.project.path || this.saving) {
      this.#restartAutoSave();
      return;
    }
    // #runSave re-arms the timer in its finally, so the next auto-save is interval-after.
    // Auto-save never prompts and never forces: a modal nobody asked for, possibly while
    // the operator is away from the machine, is worse than skipping one save, and
    // overwriting a file someone else wrote is exactly what this guard exists to stop.
    try {
      await this.#runSave(() => api.saveProject(), { rethrow: true });
    } catch (e) {
      this.#notify(
        String(e).includes(STALE_DOC)
          ? `Auto-save skipped: ${saveError(e)} Use Save to review it.`
          : String(e),
        true,
      );
    }
  }

  // ---- History scope + advanced filter (persisted per project) ----
  async #loadHistoryFilter() {
    const saved = await api.getSetting(HISTORY_FILTER_SETTING).catch(() => null);
    const base = emptyAdvanced();
    const a = saved && typeof saved.adv === 'object' && saved.adv ? saved.adv : {};
    const oneOf = (v, allowed, fallback) => (allowed.includes(v) ? v : fallback);
    this.adv = {
      methods: Array.isArray(a.methods) ? a.methods : base.methods,
      status: Array.isArray(a.status) ? a.status : base.status,
      reqBody: oneOf(a.reqBody, ['any', 'yes', 'no'], base.reqBody),
      resBody: oneOf(a.resBody, ['any', 'yes', 'no'], base.resBody),
      minMs: a.minMs ?? base.minMs,
      maxMs: a.maxMs ?? base.maxMs,
      filters: Array.isArray(a.filters) ? a.filters.map((r) => newFilter(r)) : base.filters,
    };
    this.scopeOnly = saved?.scopeOnly === true;
    // Record what we loaded so the first autosave pass doesn't rewrite it.
    this.historyKind = ['all', 'http', 'ws'].includes(saved?.kind) ? saved.kind : 'all';
    this.#historyFilterSaved = JSON.stringify({ scopeOnly: this.scopeOnly, adv: this.adv, kind: this.historyKind });
  }

  /** Save the scope + advanced filter to the project, debounced. Reads state
   *  synchronously so an $effect in HistoryView tracks every field. */
  saveHistoryFilter() {
    const json = JSON.stringify({ scopeOnly: this.scopeOnly, adv: this.adv, kind: this.historyKind });
    if (json === this.#historyFilterSaved) return;
    clearTimeout(this.#historyFilterTimer);
    this.#historyFilterTimer = setTimeout(() => this.#flushHistoryFilter(), 400);
  }

  async #flushHistoryFilter() {
    clearTimeout(this.#historyFilterTimer);
    this.#historyFilterTimer = null;
    const snapshot = { scopeOnly: this.scopeOnly, adv: this.adv, kind: this.historyKind };
    const json = JSON.stringify(snapshot);
    if (json === this.#historyFilterSaved) return;
    try {
      await api.setSetting(HISTORY_FILTER_SETTING, snapshot);
      this.#historyFilterSaved = json;
    } catch (e) {
      this.#notify(`Failed to save history filter: ${e}`, true);
    }
  }

  // ---- Intercept advanced filter (persisted per project) ----
  async #loadInterceptFilter() {
    let rules = [];
    try {
      const saved = await api.getSetting(INTERCEPT_FILTER_SETTING);
      if (saved && Array.isArray(saved.rules)) rules = saved.rules.map(normalizeInterceptRule);
    } catch {
      rules = [];
    }
    this.intercept.filter = { rules };
    // Push the loaded filter to the proxy so it takes effect immediately.
    api.setInterceptFilter(rules).catch(() => {});
  }

  /** Persist the intercept filter to the project and push it to the proxy. */
  applyInterceptFilter() {
    const rules = (this.intercept.filter.rules ?? []).map(normalizeInterceptRule);
    api.setInterceptFilter(rules).catch((e) => this.#notify(String(e), true));
    api.setSetting(INTERCEPT_FILTER_SETTING, { rules }).catch(() => {});
  }

  addInterceptFilterRule(patch = {}) {
    this.intercept.filter = { rules: [...(this.intercept.filter.rules ?? []), newInterceptRule(patch)] };
  }

  removeInterceptFilterRule(i) {
    const rules = (this.intercept.filter.rules ?? []).slice();
    rules.splice(i, 1);
    this.intercept.filter = { rules };
    this.applyInterceptFilter();
  }

  clearInterceptFilter() {
    this.intercept.filter = { rules: [] };
    this.applyInterceptFilter();
  }

  async #loadHistoryColumns() {
    const saved = await api.getSetting(HISTORY_COLUMNS_SETTING).catch(() => null);
    this.historyColumns = Array.isArray(saved) && saved.length ? normalizeColumns(saved) : [...DEFAULT_COLUMN_KEYS];
  }

  async #loadHistorySort() {
    const s = await api.getSetting(HISTORY_SORT_SETTING).catch(() => null);
    this.historySort = s && typeof s.key === 'string' && (s.dir === 1 || s.dir === -1) ? { key: s.key, dir: s.dir } : { key: 'id', dir: 1 };
  }

  /** Sort the History table by a column; clicking the active column flips direction.
   *  Persisted per project so re-opening keeps the order. */
  setHistorySort(key) {
    const cur = this.historySort;
    this.historySort = cur.key === key ? { key, dir: -cur.dir } : { key, dir: 1 };
    api.setSetting(HISTORY_SORT_SETTING, this.historySort).catch(() => {});
  }

  /** Draw the evidence card MCP asked for (see src-tauri/src/render.rs).
   *
   *  It runs here rather than in the backend because the renderer is a Canvas 2D one and
   *  the window is the only place a canvas exists. The reply always goes back, success or
   *  failure: a caller that gets nothing can only time out, and a timeout says "the
   *  window is stuck" when the truth might be "that flow has no response yet". */
  async #onRenderFlow(req) {
    const reqId = Number(req?.reqId);
    if (!reqId) return;
    let data = null;
    let error = null;
    try {
      const detail = await api.getFlow(req.flowId);
      if (!detail) throw new Error(`no flow ${req.flowId}`);
      data = renderPng(detail, req).data;
    } catch (e) {
      error = String(e?.message ?? e);
    }
    await api.renderResult(reqId, data, error).catch(() => {
      // Nobody is waiting any more. The drawing was wasted; there is nothing to report.
    });
  }

  async #loadOrganizerSort() {
    const s = await api.getSetting(ORGANIZER_SORT_SETTING).catch(() => null);
    // A key that is not a column any more (renamed or dropped) would sort by nothing
    // and leave no header marked, so fall back to "#" rather than trusting it.
    const known = s && SAVED_COLUMNS.some((c) => c.key === s.key);
    this.organizerSort = known && (s.dir === 1 || s.dir === -1) ? { key: s.key, dir: s.dir } : { key: 'n', dir: 1 };
  }

  /** Sort the Organizer's saved-requests table by a column; clicking the active column
   *  flips direction. Same contract as setHistorySort: kept across view switches and
   *  persisted per project. */
  setOrganizerSort(key) {
    const cur = this.organizerSort;
    this.organizerSort = cur.key === key ? { key, dir: -cur.dir } : { key, dir: 1 };
    api.setSetting(ORGANIZER_SORT_SETTING, this.organizerSort).catch(() => {});
  }

  async #loadHistoryHide() {
    const saved = await api.getSetting(HISTORY_HIDE_SETTING).catch(() => null);
    this.historyHide = saved && Array.isArray(saved.cats) ? { cats: saved.cats, ext: saved.ext ?? '', exclude: saved.exclude !== false } : emptyHide();
  }

  async #saveHistoryHide() {
    try {
      await api.setSetting(HISTORY_HIDE_SETTING, this.historyHide);
    } catch (e) {
      this.#notify(`Failed to save hide filter: ${e}`, true);
    }
  }

  toggleHideCategory(key) {
    const cats = this.historyHide.cats;
    this.historyHide = { ...this.historyHide, cats: cats.includes(key) ? cats.filter((c) => c !== key) : [...cats, key] };
    this.#saveHistoryHide();
  }

  setHideExt(ext) {
    this.historyHide = { ...this.historyHide, ext };
    this.#saveHistoryHide();
  }

  setHideExclude(exclude) {
    this.historyHide = { ...this.historyHide, exclude };
    this.#saveHistoryHide();
  }

  clearHide() {
    this.historyHide = emptyHide();
    this.#saveHistoryHide();
  }

  // Replace the visible History columns (persisted for this project).
  async setHistoryColumns(keys) {
    this.historyColumns = normalizeColumns(keys);
    try {
      await api.setSetting(HISTORY_COLUMNS_SETTING, this.historyColumns);
    } catch (e) {
      this.#notify(`Failed to save columns: ${e}`, true);
    }
  }

  toggleColumn(key) {
    const set = new Set(this.historyColumns);
    set.has(key) ? set.delete(key) : set.add(key);
    this.setHistoryColumns([...set]);
  }

  resetAdvanced() {
    this.adv = emptyAdvanced();
  }

  /** Any History filter that could hide rows is active. */
  get filtersActive() {
    return !!(this.filter.trim() || this.scopeOnly || this.historyKind !== 'all' || this.bodyHits || this.sitemapNode || advActive(this.adv));
  }

  /** Reset every History filter so all captured requests show again. */
  clearAllFilters() {
    this.filter = '';
    this.scopeOnly = false;
    this.historyKind = 'all';
    this.bodyHits = null;
    this.sitemapNode = null;
    this.resetAdvanced();
    this.clearHide();
  }

  // Toggle a value in one of the advanced-filter array fields (methods/status).
  toggleAdv(field, value) {
    const list = this.adv[field];
    this.adv[field] = list.includes(value) ? list.filter((v) => v !== value) : [...list, value];
  }

  // ---- Filters modal (multiple include/exclude rules) -----------------------

  addAdvFilter(patch = {}) {
    this.adv.filters = [...(this.adv.filters ?? []), newFilter(patch)];
  }
  removeAdvFilter(i) {
    this.adv.filters = (this.adv.filters ?? []).filter((_, n) => n !== i);
  }
  clearAdvFilters() {
    this.adv.filters = [];
  }
  /**
   * Append exclude rules for the common static-asset junk (js/css/images/fonts/
   * maps). Skips any rule already present, so clicking twice adds nothing new.
   * Returns how many rules were added (for the toast).
   */
  fillBasicExcludes() {
    const existing = this.adv.filters ?? [];
    const has = (field, value) =>
      existing.some(
        (r) => r.field === field && r.mode === 'exclude' && String(r.value).trim().toLowerCase() === value.toLowerCase(),
      );
    const additions = BASIC_EXCLUDE_FILTERS.filter((p) => !has(p.field, p.value)).map((p) =>
      newFilter({ field: p.field, mode: 'exclude', value: p.value }),
    );
    if (additions.length) this.adv.filters = [...existing, ...additions];
    this.notify(additions.length ? `Added ${additions.length} static-asset exclude rules` : 'Static-asset excludes already present');
    return additions.length;
  }
  /** Mute or unmute one rule without deleting it (keeps the row for later). */
  toggleAdvFilter(i) {
    this.adv.filters = (this.adv.filters ?? []).map((r, n) => (n === i ? { ...r, enabled: r.enabled === false } : r));
  }
  /** Turn every rule on or off at once (so "research all" needs no delete/re-add). */
  setAllAdvFilters(enabled) {
    this.adv.filters = (this.adv.filters ?? []).map((r) => ({ ...r, enabled: !!enabled }));
  }
  /** True when there is at least one rule and all of them are enabled. */
  get advFiltersAllOn() {
    const rules = this.adv.filters ?? [];
    return rules.length > 0 && rules.every((r) => r.enabled !== false);
  }
  /** Number of enabled rules with a value (drives the "Filters (N)" badge). */
  get advFilterCount() {
    return (this.adv.filters ?? []).filter((r) => r && r.enabled !== false && String(r.value).trim() !== '').length;
  }

}

export const store = new Store();
