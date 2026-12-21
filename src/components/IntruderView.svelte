<script>
  import CodeEditor from './CodeEditor.svelte';
  import MessageView from './MessageView.svelte';
  import SplitPane from './SplitPane.svelte';
  import ContextMenu from './ContextMenu.svelte';
  import CaptureEditor from './CaptureEditor.svelte';
  import { store } from '../lib/store.svelte.js';
  import { splitMessage } from '../lib/message.js';
  import { toCurl } from '../lib/curl.js';
  import { fmtSize, statusClass } from '../lib/format.js';
  import { ATTACK_TYPES, MARK, PAYLOAD_TYPES, MAX_REQUESTS, MAX_DELAY_MS, parseTemplate, wrapPosition, clearPositions, defaultPayloadConfig, countPayloads, rateHint } from '../lib/intruder.js';
  import { tick } from 'svelte';
  import { BRAND, brandKey } from '../lib/brand.js';
  import * as api from '../lib/api.js';
  import { save } from '@tauri-apps/plugin-dialog';

  const iv = store.intruder;
  // Persist the attack setup (template, positions, payload sets, type) with the project,
  // the way Repeater tabs already are. Results are deliberately not saved; see
  // intruderSnapshot.
  $effect(() => store.saveIntruder());
  // Results of the last attack, loaded the first time this tab is shown.
  $effect(() => {
    if (!tab.resultsLoaded) store.loadIntruderResults(tab);
  });
  // A stored row carries no bodies until it is opened.
  $effect(() => {
    if (tab.selected != null) store.loadIntruderResult(tab, tab.selected);
  });
  let tab = $derived(iv.tabs.find((t) => t.id === iv.activeId) ?? iv.tabs[0]);

  // Right-click menus: attack tab, request template, result rows and the result's
  // request / response panes (instead of the webview's default Inspect menu).
  let menu = $state(null);

  // Capture: the annotated evidence card, the same one History and Repeater open. The
  // two refs are the result's request / response panes, so a capture can mirror the view
  // each one is showing and where it is scrolled to rather than starting from the top.
  let capture = $state(null);
  let reqRef = $state();
  let resRef = $state();

  // Inline tab rename (double-click a tab, or Rename from its menu). A collection
  // created from the tab follows the new name (see store.renameIntruderTab).
  let renaming = $state(null);
  function focusSelect(node) {
    node.focus();
    node.select();
  }
  function finishRename(t, value) {
    store.renameIntruderTab(t, value);
    renaming = null;
  }

  /** Full URL of a raw request: an absolute request-target, or the tab target + path. */
  function urlOf(raw) {
    const target = String(raw || '').split('\n')[0].split(/\s+/)[1] || '/';
    if (/^https?:\/\//i.test(target)) return target;
    return `${String(tab.target || '').replace(/\/+$/, '')}${target.startsWith('/') ? '' : '/'}${target}`;
  }

  function openTplMenu(e) {
    e.preventDefault();
    const ta = document.querySelector('.intruder .req textarea.editor');
    const hasSel = !!ta && ta.selectionEnd > ta.selectionStart;
    const base = clearPositions(tab.raw);
    menu = {
      x: e.clientX,
      y: e.clientY,
      items: [
        { label: hasSel ? 'Add position on selection' : 'Insert position', hint: `${MARK}…${MARK}`, run: addPosition },
        { label: 'Clear positions', disabled: !positions.length, run: clearPos },
        'separator',
        { label: 'Save to Organizer', hint: store.organizerTargetHint, run: () => store.saveIntruderToOrganizer(tab) },
        { label: `Save all ${tab.results.length} results to Organizer`, hint: store.organizerTargetHint, disabled: !tab.results.length, run: () => store.saveAllIntruderResultsToOrganizer(tab) },
        { label: 'Send to Repeater', run: () => store.addRepeaterTab({ name: tab.name, target: tab.target, raw: base }) },
        { label: 'Send to Decoder', run: () => store.sendStringToDecoder(base) },
        { label: 'Send to Comparer', run: () => store.addToComparer(base, `${tab.name} template`, 'req') },
        'separator',
        { label: 'Copy URL', run: () => store.copyText(urlOf(base), 'URL') },
        { label: 'Copy as cURL', run: () => store.copyText(toCurl(base, tab.target), 'cURL command') },
        { label: 'Copy raw request', run: () => store.copyText(tab.raw, 'Request') },
      ],
    };
  }

  /**
   * Capture image of one result: the same action, under the same label and in the same
   * place in the menu, as History's and Repeater's.
   *
   * Two things this has to do that the other two do not. A stored row carries no bodies
   * until it is opened, so it waits for the same lazy read the detail panes use instead
   * of rendering an empty card; and it waits a tick after selecting the row, because the
   * panes for the PREVIOUS result are still the mounted ones until Svelte has flushed,
   * and their text is what `displayText()` would otherwise hand back.
   *
   * A row from a run too large to keep bodies for has nothing to capture at all. That
   * says so rather than opening an editor over a blank card.
   */
  async function openResultCapture(r) {
    tab.selected = r.n;
    await store.loadIntruderResult(tab, r.n);
    await tick();
    // The same precedence the panes themselves use, so the card shows what the screen does.
    // A row that failed carries its error where the response goes, as Repeater's capture
    // does: for a request that never got an answer, the error IS the evidence. The pane
    // shows it as a placeholder instead, which a card cannot do.
    const reqRaw = r.requestFinal || r.requestRaw || '';
    const resRaw = r.error ? String(r.error) : r.responseOriginal || r.responseRaw || '';
    if (!reqRaw && !resRaw) {
      store.notify(`Result #${r.n} was not kept in full (large run), so there is nothing to capture`, true);
      return;
    }
    const label = `${tab.name} #${r.n}`;
    let host = tab.target;
    try {
      host = new URL(tab.target).host;
    } catch {
      /* a target that will not parse is shown as typed */
    }
    capture = {
      method: reqRaw.split('\n')[0].split(/\s+/)[0] || '',
      host,
      url: urlOf(reqRaw),
      status: r.status,
      durationMs: r.timeMs,
      // The payload is what tells one result from another, so it belongs in the title.
      title: r.payloads?.length ? `${label} - ${r.payloads.join(', ')}` : label,
      // Raw text (for the Beautify toggles) + what the UI currently shows and how far it
      // is scrolled (for Follow page scroll).
      request: reqRaw,
      response: resRaw,
      requestView: reqRef?.displayText?.() || reqRaw,
      responseView: resRef?.displayText?.() || resRaw,
      reqFrac: reqRef?.visibleFraction?.() ?? null,
      resFrac: resRef?.visibleFraction?.() ?? null,
    };
  }

  /** Menu for one attack result (a row, or its request / response pane). */
  function openResultMenu(r, x, y, pane = 'row') {
    tab.selected = r.n;
    const reqRaw = r.requestRaw || '';
    const resRaw = r.error ? '' : r.responseRaw || '';
    const resBody = resRaw ? splitMessage(resRaw).body : '';
    const label = `${tab.name} #${r.n}`;
    const items = [
      { label: 'Save to Organizer', hint: store.organizerTargetHint, run: () => store.saveIntruderResultToOrganizer(tab, r) },
      { label: `Save all ${tab.results.length} results to Organizer`, hint: store.organizerTargetHint, disabled: !tab.results.length, run: () => store.saveAllIntruderResultsToOrganizer(tab) },
      { label: 'Send request to Repeater', disabled: !reqRaw, run: () => store.addRepeaterTab({ name: label, target: tab.target, raw: reqRaw }) },
      'separator',
    ];
    if (pane !== 'req') {
      items.push(
        { label: 'Copy response body', disabled: !resBody, run: () => store.copyText(resBody, 'Response body') },
        { label: 'Copy raw response', disabled: !resRaw, run: () => store.copyText(resRaw, 'Response') },
        { label: 'Send response to Decoder', disabled: !resRaw, run: () => store.sendStringToDecoder(resRaw) },
        { label: 'Send response to Comparer', disabled: !resRaw, run: () => store.addToComparer(resRaw, `${label} res`, 'res') },
      );
    }
    if (pane !== 'res') {
      if (pane === 'row') items.push('separator');
      items.push(
        { label: 'Copy URL', disabled: !reqRaw, run: () => store.copyText(urlOf(reqRaw), 'URL') },
        { label: 'Copy as cURL', disabled: !reqRaw, run: () => store.copyText(toCurl(reqRaw, tab.target), 'cURL command') },
        { label: 'Copy raw request', disabled: !reqRaw, run: () => store.copyText(reqRaw, 'Request') },
        { label: 'Send request to Comparer', disabled: !reqRaw, run: () => store.addToComparer(reqRaw, `${label} req`, 'req') },
      );
    }
    items.push(
      'separator',
      { label: 'Copy payload', disabled: !r.payloads?.length, run: () => store.copyText(r.payloads.join(', '), 'Payload') },
      // Last in the menu, as in History and Repeater. Not disabled on an empty row: the
      // bodies may simply not be fetched yet, and the handler waits for them.
      { label: 'Capture image', run: () => openResultCapture(r) },
    );
    menu = { x, y, items };
  }

  /** Menu for the results area itself (the empty space below the rows), so a right-click
   *  there gets attack-wide actions instead of the webview's Reload / Inspect menu. */
  function openResultsMenu(e) {
    // A right-click on a row is handled by that row's own menu; ignore it here.
    if (e.target.closest('.row')) return;
    e.preventDefault();
    const n = tab.results.length;
    menu = {
      x: e.clientX,
      y: e.clientY,
      items: [
        { label: `Save all ${n} results to Organizer`, hint: store.organizerTargetHint, disabled: !n, run: () => store.saveAllIntruderResultsToOrganizer(tab) },
        { label: 'Save results to a new collection', hint: `${tab.name} intruder`, disabled: !n, run: () => store.saveIntruderRunToCollection(tab) },
        { label: 'Save template to Organizer', hint: store.organizerTargetHint, run: () => store.saveIntruderToOrganizer(tab) },
        'separator',
        { label: 'Export as JSON', disabled: !n, run: () => exportResults('json') },
        { label: 'Export as XML', disabled: !n, run: () => exportResults('xml') },
        'separator',
        { label: 'Clear results', disabled: !n || tab.running, run: clearResults },
      ],
    };
  }
  function clearResults() {
    if (tab.running) return;
    tab.results = [];
    tab.selected = null;
    tab.sent = 0;
    tab.total = 0;
  }

  // ---- Export (finished attack) ----
  /** Wire request / response of a row, matching what the result detail shows. */
  const rowWireReq = (r) => r.requestFinal || r.requestRaw || '';
  const rowWireRes = (r) => (r.error ? '' : r.responseOriginal || r.responseRaw || '');

  function resultsJson() {
    return JSON.stringify(
      {
        tool: `${BRAND.name} Intruder`,
        tab: tab.name,
        target: tab.target,
        attack: tab.type,
        exportedAt: new Date().toISOString(),
        count: tab.results.length,
        results: tab.results.map((r) => {
          const req = rowWireReq(r);
          const res = rowWireRes(r);
          const out = {
            n: r.n,
            payloads: r.payloads ?? [],
            status: r.status ?? 0,
            length: r.length ?? 0,
            timeMs: r.timeMs ?? 0,
            error: r.error ?? null,
            request: req,
            response: res,
          };
          // Only when an extension changed it: the pre-encode request / decoded response.
          if (r.requestFinal && r.requestRaw) out.requestOriginal = r.requestRaw;
          if (r.responseOriginal && r.responseRaw) out.responseDecoded = r.responseRaw;
          return out;
        }),
      },
      null,
      2,
    );
  }

  // XML 1.0 forbids most control characters; drop them and escape the rest.
  const xmlText = (s) =>
    String(s ?? '')
      .replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F]/g, '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;');
  const xmlAttr = (s) => xmlText(s).replace(/"/g, '&quot;');

  function resultsXml() {
    const rows2 = tab.results.map((r) => {
      const parts = [
        `  <result n="${r.n}" status="${r.status ?? 0}" length="${r.length ?? 0}" timeMs="${r.timeMs ?? 0}">`,
        ...(r.payloads ?? []).map((p) => `    <payload>${xmlText(p)}</payload>`),
        r.error ? `    <error>${xmlText(r.error)}</error>` : '',
        `    <request>${xmlText(rowWireReq(r))}</request>`,
        `    <response>${xmlText(rowWireRes(r))}</response>`,
        r.requestFinal && r.requestRaw ? `    <requestOriginal>${xmlText(r.requestRaw)}</requestOriginal>` : '',
        r.responseOriginal && r.responseRaw ? `    <responseDecoded>${xmlText(r.responseRaw)}</responseDecoded>` : '',
        '  </result>',
      ];
      return parts.filter(Boolean).join('\n');
    });
    return [
      '<?xml version="1.0" encoding="UTF-8"?>',
      `<intruder tool="${xmlAttr(BRAND.name)}" tab="${xmlAttr(tab.name)}" target="${xmlAttr(tab.target)}" attack="${xmlAttr(tab.type)}" exportedAt="${xmlAttr(new Date().toISOString())}" count="${tab.results.length}">`,
      ...rows2,
      '</intruder>',
      '',
    ].join('\n');
  }

  async function exportResults(fmt) {
    if (!tab.results.length) return;
    const safe = String(tab.name).replace(/[^\w.-]+/g, '_') || 'attack';
    const path = await save({
      title: `Export Intruder results as ${fmt.toUpperCase()}`,
      defaultPath: `${BRAND.id}-intruder-${safe}.${fmt}`,
      filters: [{ name: `${fmt.toUpperCase()} file`, extensions: [fmt] }],
    });
    if (!path) return;
    try {
      const text = fmt === 'json' ? resultsJson() : resultsXml();
      await api.saveBinary(path, btoa(unescape(encodeURIComponent(text))));
      store.notice = { text: `Exported ${tab.results.length} results as ${fmt.toUpperCase()}`, error: false };
    } catch (e) {
      store.notice = { text: String(e), error: true };
    }
    setTimeout(() => (store.notice = null), 2500);
  }

  /** The Export button's drop-down, anchored under it. */
  function openExportMenu(e) {
    const r = e.currentTarget.getBoundingClientRect();
    const n = tab.results.length;
    menu = {
      x: r.left,
      y: r.bottom + 4,
      items: [
        { label: 'Export as JSON', hint: `${n} results`, run: () => exportResults('json') },
        { label: 'Export as XML', hint: `${n} results`, run: () => exportResults('xml') },
        'separator',
        {
          label: 'Save to Organizer (new collection)',
          hint: `${tab.name} intruder`,
          run: () => store.saveIntruderRunToCollection(tab),
        },
        { label: 'Save all results as one record', hint: store.organizerTargetHint, run: () => store.saveAllIntruderResultsToOrganizer(tab) },
      ],
    };
  }

  function openTabMenu(t, x, y) {
    iv.activeId = t.id;
    menu = {
      x,
      y,
      items: [
        { label: 'Rename', run: () => (renaming = t.id) },
        { label: 'Save to Organizer', hint: store.organizerTargetHint, run: () => store.saveIntruderToOrganizer(t) },
        { label: `Save all ${t.results.length} results to Organizer`, hint: store.organizerTargetHint, disabled: !t.results.length, run: () => store.saveAllIntruderResultsToOrganizer(t) },
        { label: 'Save results to a new collection', hint: `${t.name} intruder`, disabled: !t.results.length, run: () => store.saveIntruderRunToCollection(t) },
        { label: 'Send to Repeater', run: () => store.addRepeaterTab({ name: t.name, target: t.target, raw: clearPositions(t.raw) }) },
        'separator',
        { label: 'Duplicate', run: () => store.duplicateIntruderTab(t) },
        { label: 'Clear positions', disabled: !parseTemplate(t.raw).positions.length, run: clearPos },
        'separator',
        { label: 'Close tab', danger: true, run: () => store.closeIntruderTab(t.id) },
      ],
    };
  }
  let positions = $derived(parseTemplate(tab.raw).positions);
  // Sniper and battering ram use one shared set; the others use one per position.
  let setCount = $derived(tab.type === 'sniper' || tab.type === 'ram' ? 1 : Math.max(1, positions.length));

  // Normalize the payload sets and keep them long enough for the current attack
  // type. $effect.pre runs before the DOM updates, so the payload cards below always
  // bind to a real config object: never a hole (after switching to a multi-position
  // attack) and never a bare wordlist string (the back-compat shape).
  $effect.pre(() => {
    const cur = tab.sets;
    const base = defaultPayloadConfig();
    let changed = false;
    const complete = (s) =>
      s && typeof s === 'object' && typeof s.type === 'string' && 'list' in s && s.numbers && s.brute && s.nul && s.process;
    const next = cur.map((s) => {
      if (complete(s)) return s;
      changed = true;
      if (s && typeof s === 'object') {
        // Backfill any sub-config an older/partial set is missing, so every field binds.
        return {
          ...base,
          ...s,
          numbers: { ...base.numbers, ...s.numbers },
          brute: { ...base.brute, ...s.brute },
          nul: { ...base.nul, ...s.nul },
          process: { ...base.process, ...s.process },
        };
      }
      return { ...base, type: 'simple', list: typeof s === 'string' ? s : '' };
    });
    while (next.length < setCount) {
      next.push(defaultPayloadConfig());
      changed = true;
    }
    if (changed) tab.sets = next;
  });

  // Live payload count for a set's header, capped for display.
  function countLabel(cfg) {
    const n = countPayloads(cfg);
    const capped = n > MAX_REQUESTS;
    const shown = (capped ? MAX_REQUESTS : n).toLocaleString();
    return `${shown}${capped ? '+' : ''} payload${n === 1 ? '' : 's'}`;
  }
  function procSummary(p) {
    if (!p) return '';
    const bits = [];
    if (p.prefix) bits.push('prefix');
    if (p.suffix) bits.push('suffix');
    if (p.case && p.case !== 'none') bits.push(p.case);
    if (p.encode && p.encode !== 'none') bits.push(p.encode === 'urlall' ? 'url-all' : p.encode);
    if (p.nullByte) bits.push('null byte');
    return bits.join(', ');
  }

  let sortKey = $state('n');
  let sortDir = $state(1);
  const MAX_ROWS = 2000;
  let rows = $derived.by(() => {
    const r = tab.results.toSorted((a, b) => (a[sortKey] > b[sortKey] ? sortDir : a[sortKey] < b[sortKey] ? -sortDir : 0));
    return r.length > MAX_ROWS ? r.slice(0, MAX_ROWS) : r;
  });
  let selected = $derived(tab.results.find((r) => r.n === tab.selected));

  // When an intruder-scope extension changed a request/response, the result keeps the
  // sent (Wire) and typed/arrived forms so the detail shows a Wire / Original / Extension
  // switcher (same idea as History). Returns null when there is nothing to switch.
  function reqVariants(r) {
    if (!r) return null;
    const wire = r.requestFinal || r.requestRaw || '';
    const orig = r.requestRaw || '';
    const list = [{ id: 'final', label: 'Wire', raw: wire }];
    if (orig && orig !== wire) list.push({ id: 'original', label: 'Original', raw: orig });
    return list.length > 1 ? list : null;
  }
  function resVariants(r) {
    if (!r || r.error) return null;
    const wire = r.responseOriginal || r.responseRaw || '';
    const decoded = r.responseOriginal ? r.responseRaw || '' : '';
    const list = [{ id: 'final', label: 'Wire', raw: wire }];
    if (decoded && decoded !== wire) list.push({ id: 'decoded', label: 'Extension', raw: decoded });
    return list.length > 1 ? list : null;
  }

  function sortBy(k) {
    if (sortKey === k) sortDir = -sortDir;
    else ((sortKey = k), (sortDir = 1));
  }

  // Arrow keys browse the results in their displayed (sorted) order instead of
  // scrolling the table; Home / End jump to the first / last, PageUp / PageDown by 10.
  let rowsEl = $state();
  const ROW_KEYS = { ArrowDown: 1, ArrowUp: -1, PageDown: 10, PageUp: -10, Home: 0, End: 0 };
  // Arrow browsing listens on the window, not just the rows list: the result detail's
  // request / response panes are not focusable, so clicking one moves focus to <body>
  // and a listener on the list would never see the keys again - that is why
  // "↑ ↓ to browse" stopped working after clicking a pane.
  async function onResultsKey(e) {
    if (!(e.key in ROW_KEYS) || !rows.length || e.metaKey || e.ctrlKey || e.altKey) return;
    const el = document.activeElement;
    // Never steal arrows from something being typed in (payload lists, the request
    // template, a find bar) or from a dropdown.
    if (el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable)) return;
    // Only while browsing results: the detail is open, or focus is in the results pane.
    if (tab.selected == null && !(resultsEl && el && resultsEl.contains(el))) return;
    e.preventDefault();
    const last = rows.length - 1;
    const step = ROW_KEYS[e.key];
    let i = rows.findIndex((r) => r.n === tab.selected);
    if (e.key === 'Home') i = 0;
    else if (e.key === 'End') i = last;
    else if (i < 0) i = step > 0 ? 0 : last;
    else i = Math.max(0, Math.min(last, i + step));
    tab.selected = rows[i].n;
    await tick();
    const btn = rowsEl?.querySelector(`[data-n="${rows[i].n}"]`);
    btn?.focus({ preventScroll: true });
    btn?.scrollIntoView?.({ block: 'nearest' });
  }

  // Results table (top) / result detail (bottom): a draggable divider, remembered.
  const RESULTS_SPLIT_KEY = brandKey('split.intruder-results');
  const STACKED_KEY = brandKey('intruder.detailStacked');
  const RESULTS_SPLIT = 0.42;
  function loadResultsSplit() {
    try {
      const v = parseFloat(localStorage.getItem(RESULTS_SPLIT_KEY));
      if (v >= 0.12 && v <= 0.88) return v;
    } catch {
      // storage unavailable; use the default
    }
    return RESULTS_SPLIT;
  }
  let rsplit = $state(loadResultsSplit());
  let resultsEl = $state();
  let rdrag = false;
  function saveResultsSplit() {
    try {
      localStorage.setItem(RESULTS_SPLIT_KEY, String(rsplit));
    } catch {
      // not critical
    }
  }
  function rDown(e) {
    rdrag = true;
    e.currentTarget.setPointerCapture?.(e.pointerId);
  }
  function rMove(e) {
    if (!rdrag || !resultsEl) return;
    const r = resultsEl.getBoundingClientRect();
    rsplit = Math.min(0.88, Math.max(0.12, (e.clientY - r.top) / r.height));
  }
  function rUp() {
    if (!rdrag) return;
    rdrag = false;
    saveResultsSplit();
  }
  function resetResultsSplit() {
    rsplit = RESULTS_SPLIT;
    saveResultsSplit();
  }

  // Request / response side by side (default) or stacked, remembered.
  let stacked = $state((() => {
    try {
      return localStorage.getItem(STACKED_KEY) === '1';
    } catch {
      return false;
    }
  })());
  function toggleStacked() {
    stacked = !stacked;
    try {
      localStorage.setItem(STACKED_KEY, stacked ? '1' : '0');
    } catch {
      // not critical
    }
  }

  const columns = [
    { key: 'n', label: '#' },
    { key: 'status', label: 'Status' },
    { key: 'length', label: 'Length' },
    { key: 'timeMs', label: 'Time' },
  ];

  // ---- Payload-position undo (Ctrl/Cmd+Z) ----
  // Each "Add position" / "Clear" pushes a snapshot of the template; Ctrl+Z pops it.
  // A manual edit to the template (anything we didn't do) drops the stack, so Ctrl+Z
  // then falls back to the editor's own text undo.
  const posUndo = new Map(); // tab id -> raw snapshots
  let lastOpRaw = null;
  function posStack() {
    let s = posUndo.get(tab.id);
    if (!s) posUndo.set(tab.id, (s = []));
    return s;
  }
  $effect(() => {
    const r = tab.raw;
    if (lastOpRaw !== null && r !== lastOpRaw) {
      posUndo.get(tab.id)?.splice(0);
      lastOpRaw = r;
    }
  });
  function undoPosition() {
    const s = posUndo.get(tab.id);
    if (s?.length) {
      const prev = s.pop();
      tab.raw = prev;
      lastOpRaw = prev;
      return true;
    }
    return false;
  }
  function onReqKeydown(e) {
    if ((e.metaKey || e.ctrlKey) && !e.shiftKey && (e.key === 'z' || e.key === 'Z')) {
      if (undoPosition()) {
        e.preventDefault();
        e.stopPropagation();
      }
    }
  }

  // Wrap the current selection in the request template as a payload position
  // (Burp-style). With no selection, inserts a §payload§ placeholder at the caret.
  async function addPosition() {
    const ta = document.querySelector('.intruder .req textarea.editor');
    const start = ta ? ta.selectionStart : tab.raw.length;
    const end = ta ? ta.selectionEnd : tab.raw.length;
    posStack().push(tab.raw);
    const { raw, caret } = wrapPosition(tab.raw, start, end);
    tab.raw = raw;
    lastOpRaw = raw;
    if (ta) {
      await tick();
      ta.focus();
      ta.setSelectionRange(caret, caret);
    }
  }

  // Remove all positions, but remember the template so Ctrl+Z brings them back.
  function clearPos() {
    posStack().push(tab.raw);
    const r = clearPositions(tab.raw);
    tab.raw = r;
    lastOpRaw = r;
  }
</script>

<svelte:window onkeydown={onResultsKey} />

<div class="intruder">
  <div class="tabs" role="tablist">
    {#each iv.tabs as t (t.id)}
      <div class="tab" class:active={t.id === tab.id} role="tab" tabindex="0" aria-selected={t.id === tab.id} title="Double-click to rename" onclick={() => (iv.activeId = t.id)} ondblclick={() => (renaming = t.id)} oncontextmenu={(e) => (e.preventDefault(), openTabMenu(t, e.clientX, e.clientY))} onkeydown={(e) => e.key === 'Enter' && (iv.activeId = t.id)}>
        {#if t.running}<span class="spinner"></span>{/if}
        {#if renaming === t.id}
          <input
            class="rename"
            value={t.name}
            use:focusSelect
            onclick={(e) => e.stopPropagation()}
            onblur={(e) => finishRename(t, e.currentTarget.value)}
            onkeydown={(e) => {
              e.stopPropagation();
              if (e.key === 'Enter') finishRename(t, e.currentTarget.value);
              if (e.key === 'Escape') renaming = null;
            }}
          />
        {:else}
          <span class="name">{t.name}</span>
        {/if}
        {#if t.rawMode}<span class="rawtag" title="Raw mode: extensions are skipped for this attack">RAW</span>{/if}
        <button class="close" aria-label="Close tab" onclick={(e) => (e.stopPropagation(), store.closeIntruderTab(t.id))}>×</button>
      </div>
    {/each}
    <button class="add" title="New attack" aria-label="New attack" onclick={() => store.addIntruderTab()}>+</button>
  </div>

  <div class="toolbar">
    <input class="input mono target" bind:value={tab.target} placeholder="https://example.com" spellcheck="false" />
    <select class="input type" bind:value={tab.type} title={ATTACK_TYPES.find((a) => a.id === tab.type)?.hint}>
      {#each ATTACK_TYPES as a}<option value={a.id}>{a.label}</option>{/each}
    </select>
    <label class="conc" title="How many replies may be outstanding at once.">
      Threads <input class="input mono" type="number" min="1" max="200" bind:value={tab.concurrency} />
    </label>
    <label
      class="conc"
      title="Smallest gap between two requests leaving, for a target that rate-limits. It paces the whole attack, not each thread, so the rate holds whatever Threads is set to. 0 is no throttle."
    >
      Delay <input class="input mono" type="number" min="0" max={MAX_DELAY_MS} step="50" bind:value={tab.delayMs} /> ms
      {#if rateHint(tab.delayMs)}<span class="rate">= {rateHint(tab.delayMs)}</span>{/if}
    </label>
    {#if tab.running}
      <button class="btn" onclick={() => store.stopAttack(tab)}>Stop</button>
      <span class="dim">{tab.sent} / {tab.total}</span>
    {:else}
      <button class="btn primary" onclick={() => store.startAttack(tab)}>Start attack</button>
      {#if tab.results.length}<span class="dim">{tab.results.length} sent</span>{/if}
    {/if}
    {#if tab.error}<span class="error">{tab.error}</span>{/if}
    <span class="tgrow"></span>
    {#if store.extActiveOn('intruder')}
      <label class="rawmode" class:on={tab.rawMode} title="Raw mode: skip extensions for this attack. Each request is sent exactly as generated and responses are shown exactly as they arrived (also drops the per-request Python round trip).">
        <input type="checkbox" bind:checked={tab.rawMode} disabled={tab.running} />
        Raw
      </label>
    {/if}
    <button
      class="btn sm export"
      disabled={!tab.results.length || tab.running}
      title={tab.results.length ? 'Export the results (JSON / XML) or save them to the Organizer' : 'Run an attack first'}
      onclick={openExportMenu}
    >Export</button>
  </div>

  <div class="body">
    <SplitPane storeKey="intruder" left={config} right={output} start={0.5} />
    {#snippet config()}
      <div class="config">
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div class="panel req" onkeydown={onReqKeydown} oncontextmenu={openTplMenu}>
          <header class="panel-head">
            <span class="panel-title">Request template</span>
            <span class="dim hint">{positions.length} position{positions.length === 1 ? '' : 's'}</span>
            <div class="spacer"></div>
            <button class="btn ghost sm" title="Select text in the request, then click to mark it as a payload position ({MARK}…{MARK}). Ctrl/Cmd+Z undoes the last position." onclick={addPosition}>Add position {MARK}</button>
            <button class="btn ghost sm" title="Remove all payload positions (Ctrl/Cmd+Z to undo)" onclick={clearPos} disabled={!positions.length}>Clear</button>
          </header>
          {#key tab.id}
            <CodeEditor bind:value={tab.raw} />
          {/key}
        </div>
        <div class="panel sets">
          <header class="panel-head"><span class="panel-title">Payloads</span><span class="dim hint">pick a type per position</span></header>
          <div class="set-list">
            {#each tab.sets.slice(0, setCount) as cfg, i (i)}
              {#if cfg && typeof cfg === 'object'}
              <div class="set">
                <div class="set-head">
                  <span class="pos-label">{setCount > 1 ? `Position ${i + 1}${positions[i] ? ` (${positions[i]})` : ''}` : 'Payload set'}</span>
                  <div class="spacer"></div>
                  <select class="input sm" bind:value={cfg.type} title={PAYLOAD_TYPES.find((p) => p.id === cfg.type)?.hint}>
                    {#each PAYLOAD_TYPES as p}<option value={p.id}>{p.label}</option>{/each}
                  </select>
                  <span class="count">{countLabel(cfg)}</span>
                </div>

                {#if cfg.type === 'simple'}
                  <textarea class="input mono list" bind:value={cfg.list} spellcheck="false" placeholder="admin&#10;root&#10;1&#10;2"></textarea>
                {:else if cfg.type === 'numbers'}
                  <div class="fields">
                    <label>From<input class="input mono" type="number" bind:value={cfg.numbers.from} /></label>
                    <label>To<input class="input mono" type="number" bind:value={cfg.numbers.to} /></label>
                    <label>Step<input class="input mono" type="number" bind:value={cfg.numbers.step} /></label>
                    <label>Pad<input class="input mono" type="number" min="0" title="Zero-pad to this width" bind:value={cfg.numbers.pad} /></label>
                    <label class="chk"><input type="checkbox" bind:checked={cfg.numbers.hex} />Hex</label>
                  </div>
                {:else if cfg.type === 'brute'}
                  <div class="fields">
                    <label class="grow">Characters<input class="input mono" bind:value={cfg.brute.chars} spellcheck="false" /></label>
                    <label>Min<input class="input mono" type="number" min="1" bind:value={cfg.brute.min} /></label>
                    <label>Max<input class="input mono" type="number" min="1" bind:value={cfg.brute.max} /></label>
                  </div>
                {:else if cfg.type === 'null'}
                  <div class="fields">
                    <label>How many<input class="input mono" type="number" min="0" bind:value={cfg.nul.count} /></label>
                    <span class="dim note">Sends N requests with an empty payload (rate-limit, retry, timing tests).</span>
                  </div>
                {/if}

                <details class="proc">
                  <summary>Processing{procSummary(cfg.process) ? ` · ${procSummary(cfg.process)}` : ''}</summary>
                  <div class="fields">
                    <label class="grow">Prefix<input class="input mono" bind:value={cfg.process.prefix} spellcheck="false" /></label>
                    <label class="grow">Suffix<input class="input mono" bind:value={cfg.process.suffix} spellcheck="false" /></label>
                    <label>Case<select class="input" bind:value={cfg.process.case}><option value="none">None</option><option value="lower">lower</option><option value="upper">UPPER</option></select></label>
                    <label>Encode<select class="input" bind:value={cfg.process.encode}><option value="none">None</option><option value="url">URL-encode</option><option value="urlall">URL-encode all</option><option value="base64">Base64</option></select></label>
                    <label class="chk"><input type="checkbox" bind:checked={cfg.process.nullByte} />Add null byte</label>
                  </div>
                </details>
              </div>
              {/if}
            {/each}
          </div>
        </div>
      </div>
    {/snippet}
    {#snippet output()}
      <!-- The table stays mounted (so the focused row keeps focus for arrow keys); the
           result detail below it gets a draggable divider. -->
      <div
        class="results"
        bind:this={resultsEl}
        style="grid-template-rows: {selected ? `minmax(0, ${rsplit}fr) 8px minmax(0, ${1 - rsplit}fr)` : 'minmax(0, 1fr)'}"
      >
        <div class="table">
          <div class="row head">
            {#each columns as c}
              <button class="cell th" onclick={() => sortBy(c.key)}>{c.label}{#if sortKey === c.key}<span class="arrow">{sortDir > 0 ? '↑' : '↓'}</span>{/if}</button>
            {/each}
            <span class="cell th">Payload</span>
          </div>
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div class="rows" bind:this={rowsEl} oncontextmenu={openResultsMenu}>
            {#if !tab.results.length}
              <div class="empty dim">Mark a position, add payloads, then Start attack.</div>
            {/if}
            {#each rows as r (r.n)}
              <button class="row" data-n={r.n} class:selected={r.n === tab.selected} class:failed={r.error} onclick={() => (tab.selected = r.n)} oncontextmenu={(e) => (e.preventDefault(), openResultMenu(r, e.clientX, e.clientY, 'row'))}>
                <span class="cell dim mono">{r.n}</span>
                <span class="cell"><span class="badge {statusClass(r.status)}">{r.status || 'ERR'}</span></span>
                <span class="cell dim mono">{fmtSize(r.length)}</span>
                <span class="cell dim mono">{r.timeMs} ms</span>
                <span class="cell mono payload" title={r.payloads.join(', ')}>{r.payloads.join(', ')}</span>
              </button>
            {/each}
          </div>
        </div>
        {#if selected}
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div class="rdivider" title="Drag to resize (double-click to reset)" onpointerdown={rDown} onpointermove={rMove} onpointerup={rUp} ondblclick={resetResultsSplit}></div>
          <div class="resp">
            <div class="resp-bar">
              <span class="resp-title">Result #{selected.n}</span>
              <span class="badge {statusClass(selected.status)}">{selected.status || 'ERR'}</span>
              <span class="dim mono">{fmtSize(selected.length)} · {selected.timeMs} ms</span>
              <span class="mono resp-payload" title={selected.payloads.join(', ')}>{selected.payloads.join(', ')}</span>
              <span class="spacer"></span>
              <span class="dim keys">↑ ↓ to browse</span>
              <button class="btn ghost sm icbtn" title={stacked ? 'Show request and response side by side' : 'Stack the request above the response'} aria-label="Toggle request/response layout" onclick={toggleStacked}>
                {#if stacked}
                  <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M12 4v16" /></svg>
                {:else}
                  <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M3 12h18" /></svg>
                {/if}
              </button>
              <button class="btn ghost sm icbtn close-res" title="Close the result detail" aria-label="Close result" onclick={() => (tab.selected = null)}>×</button>
            </div>
            {#key stacked}
              <SplitPane vertical={stacked} storeKey={stacked ? 'intruder-detail-stacked' : 'intruder-detail'} left={reqOut} right={resOut} start={0.5} />
            {/key}
            {#snippet reqOut()}
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <div style="display:contents" oncontextmenu={(e) => (e.preventDefault(), openResultMenu(selected, e.clientX, e.clientY, 'req'))}>
                <MessageView
                  bind:this={reqRef}
                  title="Request #{selected.n}"
                  raw={selected.requestFinal || selected.requestRaw || ''}
                  variants={reqVariants(selected)} side="req"
                  placeholder="Request not kept for this row (large run)" />
              </div>
            {/snippet}
            {#snippet resOut()}
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <div style="display:contents" oncontextmenu={(e) => (e.preventDefault(), openResultMenu(selected, e.clientX, e.clientY, 'res'))}>
                <MessageView
                  bind:this={resRef}
                  title="Response #{selected.n}"
                  raw={selected.error ? '' : selected.responseOriginal || selected.responseRaw}
                  variants={resVariants(selected)} side="res"
                  placeholder={selected.error ? selected.error : 'Response not kept for this row (large run)'} />
              </div>
            {/snippet}
          </div>
        {/if}
      </div>
    {/snippet}
  </div>
</div>

{#if menu}
  <ContextMenu x={menu.x} y={menu.y} items={menu.items} onclose={() => (menu = null)} />
{/if}

{#if capture}
  <CaptureEditor source={capture} onclose={() => (capture = null)} />
{/if}

<style>
  .intruder {
    display: grid;
    grid-template-rows: auto auto 1fr;
    height: 100%;
  }
  .tabs {
    display: flex;
    align-items: flex-end;
    gap: 2px;
    padding: 8px 10px 0;
    overflow-x: auto;
    border-bottom: 1px solid var(--border);
    background: var(--bg-elev);
    scrollbar-width: none;
  }
  /* Pushes the Export button to the right end of the toolbar. */
  .tgrow {
    flex: 1;
  }
  /* Raw mode: skipping extensions silently changes what is sent, so it is a visible
     toggle in the bar and a badge on the tab, not a hidden preference. */
  .rawmode {
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 0 7px;
    height: 26px;
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--text-dim);
    font-size: 12px;
    cursor: pointer;
    user-select: none;
  }
  .rawmode input {
    accent-color: var(--amber);
  }
  .rawmode.on {
    border-color: color-mix(in srgb, var(--amber) 60%, transparent);
    background: color-mix(in srgb, var(--amber) 12%, transparent);
    color: var(--amber);
  }
  .rawtag {
    padding: 0 4px;
    border-radius: 4px;
    background: color-mix(in srgb, var(--amber) 22%, transparent);
    color: var(--amber);
    font: 700 9px/14px var(--sans);
    letter-spacing: 0.04em;
  }
  .rename {
    width: 110px;
    padding: 2px 5px;
    border: 1px solid var(--accent);
    border-radius: 4px;
    outline: none;
    background: var(--bg);
    color: var(--text);
    font: inherit;
  }
  .tab {
    display: flex;
    align-items: center;
    gap: 7px;
    height: 32px;
    padding: 0 6px 0 12px;
    border: 1px solid transparent;
    border-bottom: 0;
    border-radius: 8px 8px 0 0;
    color: var(--text-dim);
    font-size: 12.5px;
    cursor: default;
  }
  .tab.active {
    border-color: var(--border);
    background: var(--bg);
    color: var(--text);
  }
  .close {
    display: grid;
    place-items: center;
    width: 18px;
    height: 18px;
    border: 0;
    border-radius: 4px;
    background: none;
    color: var(--text-faint);
    font-size: 15px;
    cursor: pointer;
  }
  .close:hover {
    background: var(--bg-soft);
    color: var(--text);
  }
  .add {
    width: 28px;
    height: 28px;
    margin: 0 0 3px 4px;
    border: 0;
    border-radius: 7px;
    background: none;
    color: var(--text-dim);
    font-size: 17px;
    cursor: pointer;
  }
  .add:hover {
    background: var(--bg-hover);
    color: var(--text);
  }
  .target {
    width: min(360px, 40%);
  }
  .type {
    cursor: pointer;
  }
  .conc {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--text-dim);
    font-size: 12px;
  }
  .conc input {
    width: 60px;
  }
  .conc .rate {
    color: var(--text-faint);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .error {
    color: var(--red);
    font-size: 12px;
  }
  /* A grid row with minmax(0,1fr) gives the SplitPane a definite, fillable height
     (like History/Repeater). Without it the split sizes to its content, so the
     request editor + payload cards and the results pane shove each other around. */
  .body {
    display: grid;
    grid-template-rows: minmax(0, 1fr);
    min-height: 0;
    padding: 10px;
  }
  .config {
    display: grid;
    grid-template-rows: 1.2fr 1fr;
    gap: 10px;
    min-height: 0;
  }
  .req,
  .sets {
    min-height: 0;
  }
  .hint {
    margin-left: 8px;
    font-size: 11.5px;
  }
  /* flex:1 + min-height:0 make this the scroll area inside the (overflow:hidden)
     panel, so a tall textarea or many positions scroll here instead of pushing the
     layout around (the resize glitch). */
  .set-list {
    display: flex;
    flex: 1;
    min-height: 0;
    flex-direction: column;
    gap: 10px;
    padding: 10px;
    overflow: auto;
  }
  .set {
    display: flex;
    flex-direction: column;
    gap: 8px;
    flex: 0 0 auto;
    padding: 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--bg-soft);
    font-size: 11.5px;
  }
  .set-head {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .pos-label {
    color: var(--text-dim);
    font-weight: 600;
  }
  .count {
    color: var(--text-faint);
    font: 11px var(--mono);
    white-space: nowrap;
  }
  .set .list {
    height: 96px;
    min-height: 44px;
    max-height: 340px;
    padding: 8px 10px;
    resize: vertical;
    line-height: 1.5;
  }
  .fields {
    display: flex;
    flex-wrap: wrap;
    gap: 8px 10px;
    align-items: end;
  }
  .fields label {
    display: grid;
    gap: 3px;
    color: var(--text-dim);
  }
  .fields label.grow {
    flex: 1 1 140px;
  }
  .fields input:not([type='checkbox']),
  .fields select {
    width: 84px;
  }
  .fields label.grow input {
    width: 100%;
  }
  /* Only the payload-type select is short; the number fields in `.fields` carry no
     `sm` class, and the half of this rule that reached for them was dead. */
  .set-head .input.sm {
    height: 24px;
  }
  .chk {
    flex-direction: row !important;
    align-items: center;
    gap: 6px !important;
    align-self: end;
    padding-bottom: 4px;
    cursor: pointer;
  }
  .chk input {
    width: auto !important;
  }
  .note {
    flex: 1 1 160px;
    align-self: center;
    line-height: 1.4;
  }
  .proc {
    border-top: 1px solid var(--border);
    padding-top: 8px;
  }
  .proc summary {
    color: var(--text-dim);
    cursor: pointer;
    user-select: none;
  }
  .proc summary:hover {
    color: var(--text);
  }
  .proc .fields {
    margin-top: 8px;
  }
  /* Rows are set inline: the table alone, or table / divider / detail. */
  .results {
    display: grid;
    min-height: 0;
    margin-left: 10px;
  }
  .table {
    display: grid;
    grid-template-rows: auto 1fr;
    min-height: 0;
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    overflow: hidden;
    background: var(--bg-elev);
    font-size: 12.5px;
  }
  .rows {
    overflow: auto;
  }
  .table .row {
    display: grid;
    grid-template-columns: 56px 64px 76px 72px 1fr;
    align-items: center;
    width: 100%;
    height: 26px;
    padding: 0 8px;
    border: 0;
    border-bottom: 1px solid var(--border);
    background: none;
    color: var(--text);
    text-align: left;
    cursor: pointer;
  }
  .table .row.head {
    background: var(--bg-soft);
    cursor: default;
  }
  .table .row:hover:not(.head) {
    background: var(--bg-hover);
  }
  .table .row.selected {
    background: var(--accent-soft);
    box-shadow: inset 2px 0 0 var(--accent);
  }
  .table .row.failed .payload {
    color: var(--red);
  }
  .cell {
    overflow: hidden;
    padding: 0 6px;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .th {
    border: 0;
    background: none;
    color: var(--text-dim);
    font: inherit;
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    text-align: left;
    cursor: pointer;
  }
  .arrow {
    color: var(--accent);
  }
  .rdivider {
    display: grid;
    place-items: center;
    cursor: row-resize;
    touch-action: none;
  }
  .rdivider::after {
    content: '';
    width: 44px;
    height: 3px;
    border-radius: 2px;
    background: var(--border);
  }
  .rdivider:hover::after {
    background: var(--accent);
  }
  /* The result detail fills its area: a header bar, then request / response. */
  .resp {
    display: grid;
    grid-template-rows: auto minmax(0, 1fr);
    min-height: 0;
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    background: var(--bg-elev);
    overflow: hidden;
  }
  .resp-bar {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    padding: 4px 6px 4px 10px;
    border-bottom: 1px solid var(--border);
    font-size: 12px;
  }
  .resp-title {
    flex: none;
    font-weight: 600;
  }
  .resp-payload {
    min-width: 0;
    overflow: hidden;
    color: var(--text-dim);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .resp-bar .spacer {
    flex: 1;
  }
  .resp-bar .keys {
    flex: none;
    font-size: 11px;
  }
  .resp-bar .icbtn {
    flex: none;
  }
  .close-res {
    font-size: 16px;
    line-height: 1;
  }
  .empty {
    padding: 16px;
    text-align: center;
  }
</style>
