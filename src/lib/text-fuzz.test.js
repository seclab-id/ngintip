// The sweep that scripts/text-fuzz.mjs defines, run as part of the suite.
//
// Everything interesting here is in that file; this one exists so `npm test` fails rather
// than CI alone, and so the entry-point list cannot quietly fall behind the modules it
// claims to cover. Read the header of scripts/text-fuzz.mjs for why a worker and a
// watchdog are involved at all: a hang cannot be caught from inside the runner, because a
// synchronous loop never yields and vitest's own timeout never gets a turn.
import { describe, expect, it } from 'vitest';
import { corpus, entryPoints, MODULES, NOT_TEXT, runFuzz } from '../../scripts/text-fuzz.mjs';

import * as markdown from './markdown.js';
import * as message from './message.js';
import * as capture from './capture.js';
import * as intruder from './intruder.js';
import * as find from './find.js';
import * as diff from './diff.js';
import * as passive from './passive.js';

const MODS = { markdown, message, capture, intruder, find, diff, passive };

describe('text entry points', () => {
  // Four and a half million calls, around five seconds. It earns the time: three bugs so
  // far, two of which shipped, and all three ended the same way (a dead pane, from text a
  // target sent or a person pasted).
  it('survives the pathological corpus without stalling or throwing', async () => {
    // Thirty seconds rather than the script's ten: this runs alongside the rest of the
    // suite, so on a two-core runner the worker can be starved for a while without
    // anything being wrong. A real hang is still caught, just later. Zero progress for
    // half a minute is not scheduling pressure.
    const r = await runFuzz({ stallMs: 30_000 });
    const cases = corpus();
    if (r.stalled) {
      // A stall is the failure this whole arrangement exists for: the worker stopped
      // advancing, which is a loop that is not going to finish.
      expect.fail(
        `${r.stalled.fn} stopped making progress on input #${r.stalled.at}: ${JSON.stringify(cases[r.stalled.at])}`,
      );
    }
    const shown = r.threw
      .slice(0, 10)
      .map((t) => `${t.fn} on ${JSON.stringify(cases[t.at])}: ${t.msg}`);
    expect(shown, `${r.threw.length} input(s) threw`).toEqual([]);
    // And the sweep really ran, rather than resolving early on a worker that died quietly.
    expect(r.calls).toBeGreaterThan(1_000_000);
  }, 180_000);

  // The half of the mechanism that keeps working after today. Add a text function to any
  // of these modules and this fails until it is either swept or written down as something
  // else, with the reason. Both 0.5.0 bugs were in functions nobody had thought to feed
  // rubbish to, so "somebody will remember" is exactly what did not happen.
  it('sweeps every exported function, or says why not', () => {
    const covered = new Set(entryPoints(MODS).map(([, key]) => key));
    const missing = [];
    for (const name of MODULES) {
      for (const [fn, value] of Object.entries(MODS[name])) {
        if (typeof value !== 'function') continue; // constants and rule tables
        const key = `${name}.${fn}`;
        if (!covered.has(key) && !NOT_TEXT[key]) missing.push(key);
      }
    }
    expect(missing, 'add these to entryPoints(), or to NOT_TEXT with a reason').toEqual([]);
  });

  it('keeps NOT_TEXT honest', () => {
    // A name that no longer exists, or one that is swept after all, means the list is
    // being used as a place to park things rather than to record a decision.
    const live = new Set();
    for (const name of MODULES) {
      for (const [fn, value] of Object.entries(MODS[name])) {
        if (typeof value === 'function') live.add(`${name}.${fn}`);
      }
    }
    const covered = new Set(entryPoints(MODS).map(([, key]) => key));
    for (const key of Object.keys(NOT_TEXT)) {
      expect(live.has(key), `${key} is in NOT_TEXT but no longer exported`).toBe(true);
      expect(covered.has(key), `${key} is in NOT_TEXT but also swept`).toBe(false);
      expect(NOT_TEXT[key].length, `${key} needs a reason`).toBeGreaterThan(10);
    }
  });

  it('builds the same corpus every run, so a failure reproduces', () => {
    const a = corpus();
    const b = corpus();
    expect(a.length).toBe(b.length);
    expect(a[0]).toBe(b[0]);
    expect(a[a.length - 1]).toBe(b[b.length - 1]);
    // The two inputs that shipped as bugs are in it by name, not by luck.
    expect(a).toContain('```js title\n- a');
    expect(a).toContain('  - a\n- a');
    // And a different seed really is a different corpus.
    expect(corpus({ seed: 99 }).at(-200)).not.toBe(a.at(-200));
  });
});
