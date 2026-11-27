import { describe, expect, it } from 'vitest';
import {
  MARK,
  MAX_DELAY_MS,
  pacer,
  rateHint,
  parseTemplate,
  stripMarkers,
  generate,
  wrapPosition,
  clearPositions,
  resolvePayloads,
  countPayloads,
  processPayload,
  defaultPayloadConfig,
} from './intruder.js';

const tpl = `GET /u?id=${MARK}1${MARK}&t=${MARK}x${MARK} HTTP/1.1\n\n`;

describe('intruder templates', () => {
  it('parses positions and strips markers', () => {
    const { positions } = parseTemplate(tpl);
    expect(positions).toEqual(['1', 'x']);
    expect(stripMarkers(tpl)).toBe('GET /u?id=1&t=x HTTP/1.1\n\n');
    expect(parseTemplate('no marks').positions).toEqual([]);
  });

  it('leaves an unmatched marker literal', () => {
    expect(parseTemplate(`a${MARK}b`).positions).toEqual([]);
    expect(stripMarkers(`a${MARK}b`)).toBe(`a${MARK}b`);
  });
});

describe('generate', () => {
  it('sniper: one position at a time, others default', () => {
    const g = generate(tpl, 'sniper', ['A\nB']);
    expect(g.count).toBe(4);
    expect(g.requests[0].request).toContain('id=A&t=x');
    expect(g.requests[1].request).toContain('id=B&t=x');
    expect(g.requests[2].request).toContain('id=1&t=A');
    expect(g.requests[3].request).toContain('id=1&t=B');
  });

  it('battering ram: same payload everywhere', () => {
    const g = generate(tpl, 'ram', ['A\nB']);
    expect(g.count).toBe(2);
    expect(g.requests[0].request).toContain('id=A&t=A');
    expect(g.requests[1].request).toContain('id=B&t=B');
  });

  it('pitchfork: parallel, shortest set wins', () => {
    const g = generate(tpl, 'pitchfork', ['a1\na2\na3', 'b1\nb2']);
    expect(g.count).toBe(2);
    expect(g.requests[0].request).toContain('id=a1&t=b1');
    expect(g.requests[1].request).toContain('id=a2&t=b2');
  });

  it('cluster bomb: every combination', () => {
    const g = generate(tpl, 'cluster', ['a1\na2', 'b1\nb2\nb3']);
    expect(g.total).toBe(6);
    expect(g.count).toBe(6);
    expect(g.requests[0].request).toContain('id=a1&t=b1');
    expect(g.requests[5].request).toContain('id=a2&t=b3');
    expect(g.requests.map((r) => r.payloads.join(','))).toContain('a2,b1');
  });

  it('reports when there are no positions', () => {
    expect(generate('GET / HTTP/1.1\n\n', 'sniper', ['x']).error).toMatch(/No payload positions/);
  });

  it('accepts payload-type configs, not just wordlist strings', () => {
    // Numbers generator into a battering ram (same payload in both positions).
    const g = generate(tpl, 'ram', [{ type: 'numbers', numbers: { from: 1, to: 3, step: 1 } }]);
    expect(g.count).toBe(3);
    expect(g.requests[0].request).toContain('id=1&t=1');
    expect(g.requests[2].request).toContain('id=3&t=3');
  });

  it('reports a payload generator error (brute forcer with no characters)', () => {
    const g = generate(tpl, 'sniper', [{ type: 'brute', brute: { chars: '', min: 1, max: 2 } }]);
    expect(g.error).toMatch(/character/i);
  });
});

describe('payload generators', () => {
  it('numbers: range, step, zero-pad and hex', () => {
    expect(resolvePayloads({ type: 'numbers', numbers: { from: 1, to: 3, step: 1 } }).list).toEqual(['1', '2', '3']);
    expect(resolvePayloads({ type: 'numbers', numbers: { from: 0, to: 10, step: 5 } }).list).toEqual(['0', '5', '10']);
    expect(resolvePayloads({ type: 'numbers', numbers: { from: 3, to: 1, step: 1 } }).list).toEqual(['3', '2', '1']);
    expect(resolvePayloads({ type: 'numbers', numbers: { from: 1, to: 3, step: 1, pad: 3 } }).list).toEqual(['001', '002', '003']);
    expect(resolvePayloads({ type: 'numbers', numbers: { from: 10, to: 12, step: 1, hex: true } }).list).toEqual(['a', 'b', 'c']);
  });

  it('brute forcer: every combination across the length range', () => {
    const r = resolvePayloads({ type: 'brute', brute: { chars: 'ab', min: 1, max: 2 } });
    expect(r.list).toEqual(['a', 'b', 'aa', 'ab', 'ba', 'bb']);
    expect(countPayloads({ type: 'brute', brute: { chars: 'abc', min: 1, max: 2 } })).toBe(3 + 9);
  });

  it('null payloads: N empty strings', () => {
    expect(resolvePayloads({ type: 'null', nul: { count: 3 } }).list).toEqual(['', '', '']);
    expect(countPayloads({ type: 'null', nul: { count: 4 } })).toBe(4);
  });

  it('a plain string is treated as a simple list (back-compat)', () => {
    expect(resolvePayloads('a\n\nb\nc').list).toEqual(['a', 'b', 'c']);
    expect(countPayloads('a\nb')).toBe(2);
  });

  it('processing: case, prefix/suffix, encodings and null byte', () => {
    expect(processPayload('Ab', { case: 'lower' })).toBe('ab');
    expect(processPayload('Ab', { case: 'upper' })).toBe('AB');
    expect(processPayload('x', { prefix: '<', suffix: '>' })).toBe('<x>');
    expect(processPayload('a b&c', { encode: 'url' })).toBe('a%20b%26c');
    expect(processPayload('a ', { encode: 'urlall' })).toBe('%61%20');
    expect(processPayload('AB', { encode: 'base64' })).toBe('QUI=');
    expect(processPayload('x', { nullByte: true })).toBe('x\u0000');
    // Applied across a generated list.
    const r = resolvePayloads({ type: 'numbers', numbers: { from: 1, to: 2, step: 1 }, process: { prefix: 'id-' } });
    expect(r.list).toEqual(['id-1', 'id-2']);
  });

  it('defaultPayloadConfig is a fresh simple-list config each time', () => {
    const a = defaultPayloadConfig();
    const b = defaultPayloadConfig();
    expect(a.type).toBe('simple');
    expect(a).not.toBe(b);
    expect(a.numbers).not.toBe(b.numbers);
  });

  it('wrapPosition marks a selection and clearPositions removes markers', () => {
    const raw = 'GET /u?id=1 HTTP/1.1\n\n';
    // Wrap the "1" (index 10..11).
    const w = wrapPosition(raw, 10, 11);
    expect(w.raw).toBe(`GET /u?id=${MARK}1${MARK} HTTP/1.1\n\n`);
    expect(w.caret).toBe(13); // just after the closing marker
    expect(parseTemplate(w.raw).positions).toEqual(['1']);
    // No selection -> a §payload§ placeholder at the caret.
    const p = wrapPosition('GET / HTTP/1.1\n\n', 4, 4);
    expect(p.raw).toContain(`${MARK}payload${MARK}`);
    // Clear removes every marker.
    expect(clearPositions(w.raw)).toBe(raw);
  });
});

describe('null payloads without positions', () => {
  const RAW = 'POST /login HTTP/1.1\nHost: x\n\nuser=admin';

  it('sends the request as it stands, N times', () => {
    // A null-payload attack substitutes nothing (rate limits, retries, races), so
    // demanding a payload position would mean marking a spot to fill it with nothing.
    const g = generate(RAW, 'sniper', [{ type: 'null', nul: { count: 3 } }]);
    expect(g.error).toBeUndefined();
    expect(g.count).toBe(3);
    expect(g.requests.map((r) => r.request)).toEqual([RAW, RAW, RAW]);
    expect(g.requests[0].payloads).toEqual([]);
  });

  it('still refuses any other payload type with no positions', () => {
    const g = generate(RAW, 'sniper', [{ type: 'list', list: 'a\nb' }]);
    expect(g.error).toMatch(/No payload positions/);
    expect(g.requests).toEqual([]);
  });

  it('leaves the normal path alone when positions exist', () => {
    const g = generate('GET /?q=\u00a7x\u00a7 HTTP/1.1\n\n', 'sniper', [{ type: 'null', nul: { count: 2 } }]);
    expect(g.count).toBe(2);
    // Substituted with the empty payload, not sent raw with the markers still in it.
    expect(g.requests[0].request).not.toContain('\u00a7');
  });
});

describe('pacer', () => {
  // A hand-wound clock, so these assert the schedule rather than the host's timing.
  const clock = (start = 1000) => {
    let t = start;
    return { now: () => t, advance: (ms) => (t += ms) };
  };

  it('sends the first request at once and spaces the ones after it', () => {
    const c = clock();
    const wait = pacer(() => 250, c.now);
    expect(wait()).toBe(0);
    c.advance(10); // the reply came back fast
    expect(wait()).toBe(240); // still leaves at the 250 ms slot
  });

  it('paces the attack as a whole, not each thread', () => {
    // Four threads asking at the same instant must leave 250 ms apart, which is the
    // whole point: 20 requests per 5 seconds is a limit on the total, not per thread.
    const c = clock();
    const wait = pacer(() => 250, c.now);
    expect([wait(), wait(), wait(), wait()]).toEqual([0, 250, 500, 750]);
  });

  it('does not burst to catch up after a slow patch', () => {
    const c = clock();
    const wait = pacer(() => 250, c.now);
    wait();
    c.advance(5000); // one request hung for five seconds
    expect(wait()).toBe(0); // the slot is long past: go now, do not fire a backlog
    c.advance(10);
    expect(wait()).toBe(240); // and carry on at the set pace
  });

  it('picks up a delay changed part way through an attack', () => {
    const c = clock();
    let delay = 250;
    const wait = pacer(() => delay, c.now);
    expect(wait()).toBe(0);
    delay = 1000; // 429s started coming back, so the operator slowed it down
    c.advance(250);
    expect(wait()).toBe(0); // the 250 ms slot had arrived
    c.advance(10);
    expect(wait()).toBe(990); // the next one waits the new interval
  });

  it('treats nothing, a blank box and a negative number as no throttle', () => {
    const c = clock();
    for (const v of [0, null, undefined, '', NaN, -50]) {
      const wait = pacer(() => v, c.now);
      expect(wait(), String(v)).toBe(0);
      expect(wait(), String(v)).toBe(0); // and keeps returning 0, not just the first time
    }
  });

  it('caps an absurd delay instead of parking the attack', () => {
    const c = clock();
    const wait = pacer(() => 10 ** 9, c.now);
    wait();
    expect(wait()).toBe(MAX_DELAY_MS);
  });
});

describe('rateHint', () => {
  it('reads the interval back as the rate the limit was quoted in', () => {
    // The case this feature exists for: 20 requests per 5 seconds.
    expect(rateHint(250)).toBe('4/s');
    expect(rateHint(100)).toBe('10/s');
    expect(rateHint(1000)).toBe('1/s');
    expect(rateHint(300)).toBe('3.3/s');
    expect(rateHint(2000)).toBe('1 per 2s');
    expect(rateHint(1500)).toBe('1 per 1.5s');
  });

  it('says nothing when there is no throttle', () => {
    for (const v of [0, null, undefined, '', NaN, -5]) expect(rateHint(v), String(v)).toBe('');
  });
});
