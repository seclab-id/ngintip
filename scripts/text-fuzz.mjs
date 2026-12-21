#!/usr/bin/env node
// Sweeps every text entry point in src/lib with pathological notes and bodies, and fails
// on the two endings that a unit test cannot see.
//
// WHY THIS EXISTS. Two bugs with one shape reached 0.5.0, both in the note renderer,
// both on text a person would paste without thinking:
//
//   ```js title       a line one pattern called a block opener and another refused to
//                     consume, so the index stood still and the loop spun until the heap
//                     died. Reported as "the preview freezes".
//   "  - a\n- b"      an indented first list item and a flat second one closed every open
//                     level, then read a field off `undefined`. The throw lands in the
//                     `$derived` behind the preview, which takes the pane, not the note.
//
// Neither is catchable from inside vitest. A throw inside a render is swallowed by the
// fallback in `renderMarkdown`, and a hang is worse: a synchronous loop never yields, so
// the runner hangs WITH it rather than timing it out, and CI goes quiet instead of red.
// So the sweep runs in a worker thread and the watchdog sits outside it: no progress for
// `stallMs` means the worker is terminated and the exact (function, input) is reported.
// That is the whole point of the machinery, and the reason it is not a plain test file.
//
// Run it directly for a longer, different sweep:
//   node scripts/text-fuzz.mjs                  the fixed corpus CI runs
//   FUZZ_SEED=7 FUZZ_RANDOM=200000 node scripts/text-fuzz.mjs
//
// The default corpus is seeded and therefore identical on every run: this is a regression
// net first, a discovery tool second. Change the seed to go hunting.

import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { fileURLToPath } from 'node:url';
import { Worker, workerData } from 'node:worker_threads';

const SELF = fileURLToPath(import.meta.url);
const LIB = new URL('../src/lib/', import.meta.url);

/** The modules whose exports this file is responsible for. */
export const MODULES = ['markdown', 'message', 'capture', 'intruder', 'find', 'diff', 'passive'];

/**
 * Exported functions that are NOT fed text, with the reason each one is out of scope.
 *
 * The test asserts that every exported function is either swept below or named here, so
 * a new text function cannot join these modules without somebody deciding which it is.
 * That check is the half of this mechanism that keeps working after today.
 */
export const NOT_TEXT = {
  'capture.buildSnapshot': 'takes a message model and a canvas to measure with',
  'capture.drawShape': 'draws on a canvas 2d context',
  'capture.drawShapes': 'draws on a canvas 2d context',
  'capture.drawSnapshot': 'draws on a canvas 2d context',
  'capture.hitTest': 'takes a built snapshot and a pixel position',
  'capture.lineContentRect': 'takes a built snapshot and indices',
  'capture.wordAt': 'takes a built snapshot and indices',
  'intruder.defaultPayloadConfig': 'takes nothing',
  'intruder.pacer': 'takes a delay in milliseconds',
  'intruder.rateHint': 'takes a delay in milliseconds',
  'passive.flowInScope': 'takes a flow object and a scope set; the text half is parseScope',
  'passive.flowTokens': 'takes a flow object, and reads only its path and mime',
};

/** Tokens that mean something to a block-level branch, plus the inline and HTTP ones.
 *  Pairs and triples of these are what found both 0.5.0 bugs: the failures were branches
 *  disagreeing with each other, so single lines never reach them. */
const TOKENS = [
  '```', '~~~', '```js title', '```a`b', '``` {x}', '~~~ y z',
  '#', '# h', '######', '#######',
  '>', '>>', '> q', '    >',
  '---', '***', '___',
  '-', '- a', '* a', '+ a', '1. a', '1) a', '999999999. a', '0. a',
  '  - a', '\t- a', '    - a', '- [ ] a', '- [x] a', '- []a',
  '|', '|a|b|', '|-|-|', '| :-: | -: |', 'a|b', '-|-',
  '**', '`', '[', '](', '![](', '[a](javascript:x)', '<', '&', '&amp;', '&#39',
  '{"a":', '[{', '}]', '"', '\\"', '{}', '[]',
  '<script>', '</p>', '<pre>', '<!--', '-->', '<a href=',
  'HTTP/1.1 200 OK', 'GET / HTTP/1.1', 'Host: a', 'Cookie: a=b', 'Set-Cookie: a=b; Path=/',
  'Authorization: Bearer x', 'Content-Type: application/json',
  '\u00a7a\u00a7', '', ' ', '\t', 'x',
];

/** Single characters, including the ones that are only half of something. */
const ALPHA = ['`', '~', '#', '>', '-', '*', '_', '|', '[', ']', '(', ')', '!', '<', '/', '"', "'",
  '\\', '&', ';', ':', '=', ',', '.', '{', '}', '\u00a7', '\n', '\r', '\t', ' ', 'a', '1',
  '\ud83d', '\udc00', '\u00ad', '\u0000'];

/** The corpus. Seeded, so a failure reported by CI reproduces exactly. */
export function corpus({ seed = 0x2f6e2b1, random = 40000 } = {}) {
  const out = [];
  for (const a of TOKENS) for (const b of TOKENS) out.push(`${a}\n${b}`);
  for (const a of TOKENS) for (const b of TOKENS) out.push(`${a}${b}`);
  // Triples over a narrower set: the full cross product of 70 tokens would be 343k notes
  // and most of the value is in the block-level ones meeting each other.
  const BLOCK = TOKENS.slice(0, 36);
  for (const a of BLOCK) for (const b of BLOCK) for (const c of BLOCK) out.push(`${a}\n${b}\n${c}`);
  let s = seed >>> 0;
  const rnd = () => ((s = (Math.imul(s, 1103515245) + 12345) >>> 0) / 0x100000000);
  for (let n = 0; n < random; n++) {
    const len = 1 + Math.floor(rnd() * 60);
    let str = '';
    for (let k = 0; k < len; k++) str += ALPHA[Math.floor(rnd() * ALPHA.length)];
    out.push(str);
  }
  // Repetition, where one branch meets itself, which is where the stack and the quadratic
  // inline patterns used to go.
  for (const a of TOKENS) { out.push(`${a}\n`.repeat(50)); out.push(a.repeat(80)); }
  for (const a of ALPHA) out.push(a.repeat(5000));
  return out;
}

/** Load the real modules in a plain worker. `brand.js` imports package.json without an
 *  import attribute, which vite allows and node does not, so serve JSON the way vite
 *  does rather than changing product code to suit this file. */
async function loadModules() {
  registerHooks({
    load(url, context, next) {
      if (!url.endsWith('.json')) return next(url, context);
      const data = JSON.parse(readFileSync(new URL(url), 'utf8'));
      const named = Object.keys(data).filter((k) => {
        if (!/^[A-Za-z_$][\w$]*$/.test(k)) return false;
        try { new Function(`"use strict"; const ${k} = 1;`); return true; } catch { return false; }
      });
      const source = `const d = ${JSON.stringify(data)};\nexport default d;\n${named
        .map((n) => `export const ${n} = d[${JSON.stringify(n)}];`)
        .join('\n')}`;
      return { format: 'module', source, shortCircuit: true };
    },
  });
  const mods = {};
  for (const name of MODULES) mods[name] = await import(new URL(`${name}.js`, LIB).href);
  return mods;
}

const THEME = { text: '#fff', blue: '#00f', green: '#0f0', pink: '#f0f', amber: '#fa0', cyan: '#0ff', dim: '#888' };

/**
 * Every entry point, as [label, module.export, call]. One label per ARGUMENT SHAPE, not
 * per function: `softWrapLong` is swept three ways because the chunk loop only misbehaves
 * when backing off the boundary has nowhere to go.
 */
export function entryPoints({ markdown, message, capture, intruder, find, diff, passive }) {
  return [
    ['renderMarkdown', 'markdown.renderMarkdown', (s) => markdown.renderMarkdown(s)],
    ['safeHref', 'markdown.safeHref', (s) => markdown.safeHref(s)],

    ['splitMessage', 'message.splitMessage', (s) => message.splitMessage(s)],
    ['contentType', 'message.contentType', (s) => message.contentType(s)],
    ['softWrapLong', 'message.softWrapLong', (s) => message.softWrapLong(s)],
    ['softWrapLong(2)', 'message.softWrapLong', (s) => message.softWrapLong(s, 2)],
    ['softWrapLong(1)', 'message.softWrapLong', (s) => message.softWrapLong(s, 1)],
    ['splitTruncation', 'message.splitTruncation', (s) => message.splitTruncation(s)],
    ['stripTruncation', 'message.stripTruncation', (s) => message.stripTruncation(s)],
    ['prettyJsonText', 'message.prettyJsonText', (s) => message.prettyJsonText(s)],
    ['prettyJsonText(cut)', 'message.prettyJsonText', (s) => message.prettyJsonText(s, true)],
    ['prettyJson', 'message.prettyJson', (s) => message.prettyJson(s)],
    ['prettyBody', 'message.prettyBody', (s) => message.prettyBody(s)],
    ['formatMarkup', 'message.formatMarkup', (s) => message.formatMarkup(s)],
    ['htmlBody', 'message.htmlBody', (s) => message.htmlBody(s)],

    ['bodyType', 'capture.bodyType', (s) => capture.bodyType(s)],
    ['tokenizeLine:json', 'capture.tokenizeLine', (s) => capture.tokenizeLine(s, 'json', THEME)],
    ['tokenizeLine:markup', 'capture.tokenizeLine', (s) => capture.tokenizeLine(s, 'markup', THEME)],
    ['tokenizeLine:plain', 'capture.tokenizeLine', (s) => capture.tokenizeLine(s, '', THEME)],

    ['parseTemplate', 'intruder.parseTemplate', (s) => intruder.parseTemplate(s)],
    ['stripMarkers', 'intruder.stripMarkers', (s) => intruder.stripMarkers(s)],
    ['clearPositions', 'intruder.clearPositions', (s) => intruder.clearPositions(s)],
    ['wrapPosition', 'intruder.wrapPosition', (s) => intruder.wrapPosition(s, 0, Math.min(3, s.length))],
    ['wrapPosition(tail)', 'intruder.wrapPosition', (s) => intruder.wrapPosition(s, Math.max(0, s.length - 2), s.length)],
    ['processPayload', 'intruder.processPayload', (s) => intruder.processPayload(s, { prefix: '<', suffix: '>', urlEncode: true, case: 'upper' })],
    ['resolvePayloads', 'intruder.resolvePayloads', (s) => intruder.resolvePayloads({ type: 'list', list: s })],
    ['countPayloads', 'intruder.countPayloads', (s) => intruder.countPayloads({ type: 'list', list: s })],
    ['generate:sniper', 'intruder.generate', (s) => intruder.generate(s, 'sniper', [['a', 'b']])],
    ['generate:battering', 'intruder.generate', (s) => intruder.generate(s, 'battering', [['a', 'b']])],
    ['generate:pitchfork', 'intruder.generate', (s) => intruder.generate(s, 'pitchfork', [['a', 'b'], ['c']])],
    ['generate:cluster', 'intruder.generate', (s) => intruder.generate(s, 'cluster', [['a', 'b'], ['c', 'd']])],

    ['escapeLiteral', 'find.escapeLiteral', (s) => find.escapeLiteral(s)],
    ['matchRanges', 'find.matchRanges', (s) => find.matchRanges(s, s.slice(0, 8))],
    // The query is the untrusted half here: a pattern that can match nothing at all is
    // how a scan loop stops moving, which is why `matchRanges` carries a guard already.
    ['matchRanges:regex', 'find.matchRanges', (s) => find.matchRanges('abc\n'.repeat(40), s, { regex: true })],
    ['matchRanges:word', 'find.matchRanges', (s) => find.matchRanges('abc\n'.repeat(40), s, { regex: true, word: true })],
    ['markHtmlRanges', 'find.markHtmlRanges', (s) => find.markHtmlRanges(s, [[0, 3], [2, 9], [s.length - 1, s.length + 5]])],

    ['lineDiff', 'diff.lineDiff', (s) => diff.lineDiff(s, [...s].reverse().join(''))],
    ['diffStats', 'diff.diffStats', (s) => diff.diffStats(diff.lineDiff(s, s.slice(1)).ops ?? [])],

    ['parseScope', 'passive.parseScope', (s) => passive.parseScope(s)],
    ['ruleError', 'passive.ruleError', (s) => passive.ruleError({ pattern: s, flags: '' })],
    ['compileRules', 'passive.compileRules', (s) => passive.compileRules([{ pattern: s, flags: 'g' }])],
    ['scanText', 'passive.scanText', (s) => passive.scanText(s, 'response')],
    ['scanText:custom', 'passive.scanText', (s) => passive.scanText('abc\n'.repeat(40), 'response', passive.compileRules([{ pattern: s, flags: 'g' }]))],
    ['scanResponseHeaders', 'passive.scanResponseHeaders', (s) => passive.scanResponseHeaders(s)],
    ['scanFlow', 'passive.scanFlow', (s) => passive.scanFlow({ requestRaw: s, responseRaw: s })],
  ];
}

// ---- worker side -----------------------------------------------------------

async function sweepInWorker({ progress, corpusOpts }) {
  const { parentPort } = await import('node:worker_threads');
  const counter = new Int32Array(progress);
  const mods = await loadModules();
  const fns = entryPoints(mods);
  const cases = corpus(corpusOpts);
  parentPort.postMessage({ ready: fns.map(([label]) => label), cases: cases.length });
  // Function-major, so a stall names one function and the per-function cost is visible.
  for (let f = 0; f < fns.length; f++) {
    const t0 = Date.now();
    for (let n = 0; n < cases.length; n++) {
      Atomics.store(counter, 0, n);
      Atomics.store(counter, 1, f);
      Atomics.add(counter, 2, 1);
      try {
        fns[f][2](cases[n]);
      } catch (e) {
        parentPort.postMessage({ threw: { fn: fns[f][0], at: n, msg: String(e?.message ?? e).slice(0, 200) } });
      }
    }
    parentPort.postMessage({ timing: { fn: fns[f][0], ms: Date.now() - t0 } });
  }
  parentPort.postMessage({ done: true });
}

if (workerData?.ngintipTextFuzz) {
  await sweepInWorker(workerData.ngintipTextFuzz);
}

// ---- main side -------------------------------------------------------------

/**
 * Run the sweep with the watchdog outside it. Resolves with what happened; it never
 * throws for a product failure, so the caller decides how to report one.
 *
 * `stallMs` is generous on purpose. A single case costs microseconds, so ten seconds of
 * no movement is not a slow machine, it is a loop that has stopped advancing.
 */
export function runFuzz({ seed, random, stallMs = 10_000, onTiming } = {}) {
  const corpusOpts = { ...(seed !== undefined && { seed }), ...(random !== undefined && { random }) };
  return new Promise((resolve, reject) => {
    const progress = new SharedArrayBuffer(12);
    const counter = new Int32Array(progress);
    const worker = new Worker(SELF, { workerData: { ngintipTextFuzz: { progress, corpusOpts } } });
    const threw = [];
    let labels = [];
    let total = 0;
    let last = -1;
    let stillFor = 0;

    const finish = (result) => {
      clearInterval(tick);
      worker.terminate();
      resolve({ threw, labels, total, calls: Atomics.load(counter, 2), ...result });
    };
    const tick = setInterval(() => {
      const calls = Atomics.load(counter, 2);
      if (calls === last) stillFor += 500;
      else { stillFor = 0; last = calls; }
      if (stillFor >= stallMs) {
        finish({ stalled: { fn: labels[Atomics.load(counter, 1)] ?? '?', at: Atomics.load(counter, 0) } });
      }
    }, 500);

    worker.on('message', (m) => {
      if (m.ready) { labels = m.ready; total = m.cases; }
      if (m.threw) threw.push(m.threw);
      if (m.timing) onTiming?.(m.timing);
      if (m.done) finish({ stalled: null });
    });
    worker.on('error', (e) => { clearInterval(tick); reject(e); });
  });
}

async function main() {
  const seed = process.env.FUZZ_SEED ? Number(process.env.FUZZ_SEED) : undefined;
  const random = process.env.FUZZ_RANDOM ? Number(process.env.FUZZ_RANDOM) : undefined;
  const verbose = process.argv.includes('--timings');
  const t0 = Date.now();
  const r = await runFuzz({ seed, random, onTiming: verbose ? ({ fn, ms }) => console.log(`  ${fn}: ${ms} ms`) : undefined });
  console.log(`${r.total} inputs x ${r.labels.length} entry points = ${r.calls} calls in ${Date.now() - t0} ms`);
  if (r.stalled) {
    const input = corpus({ seed, random })[r.stalled.at];
    console.error(`STALLED in ${r.stalled.fn} on input #${r.stalled.at}: ${JSON.stringify(input)}`);
    console.error('No progress for ten seconds. That is a loop that stopped advancing, not a slow machine.');
  }
  for (const t of r.threw.slice(0, 20)) {
    console.error(`THREW in ${t.fn} on #${t.at}: ${t.msg}`);
    console.error(`  input: ${JSON.stringify(corpus({ seed, random })[t.at])}`);
  }
  if (r.threw.length > 20) console.error(`...and ${r.threw.length - 20} more`);
  const bad = Boolean(r.stalled) || r.threw.length > 0;
  console.log(bad ? 'FAIL' : 'clean');
  process.exit(bad ? 1 : 0);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) await main();
