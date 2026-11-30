// A browser is launched with --proxy-server and can never be re-pointed afterwards, so
// two things have to be decided outside the browser: whether there is a listener to
// launch into at all, and whether a listener change has stranded a window already open.
// Both are pure, so they are pinned here rather than in a mounted app.
import { describe, expect, it } from 'vitest';
import { isWildcard, proxyHostFor, proxyReachable, proxyUrl, strandedMessage, whyNoListener } from './net.js';

const L = (host, port, extra = {}) => ({ id: `${host}:${port}`, host, port, enabled: true, running: true, ...extra });

describe('the address a browser is pointed at', () => {
  it.each(['0.0.0.0', '::', '', '  ', '[::]'])('%s is a wildcard bind', (h) => {
    expect(isWildcard(h)).toBe(true);
  });
  it.each(['127.0.0.1', '192.168.1.10', 'localhost'])('%s is an address of its own', (h) => {
    expect(isWildcard(h)).toBe(false);
  });

  it('sends the browser to loopback for a wildcard bind, and to the address otherwise', () => {
    expect(proxyHostFor('0.0.0.0')).toBe('127.0.0.1');
    expect(proxyHostFor('192.168.1.10')).toBe('192.168.1.10');
    expect(proxyUrl('0.0.0.0', 8080)).toBe('http://127.0.0.1:8080');
    expect(proxyUrl('192.168.1.10', 9090)).toBe('http://192.168.1.10:9090');
  });
});

describe('proxyReachable', () => {
  const at = { host: '127.0.0.1', port: 8080 };

  it('is true while the listener it was launched against is up', () => {
    expect(proxyReachable([L('127.0.0.1', 8080)], at)).toBe(true);
  });

  it('is false once the port is changed under it', () => {
    // The reported bug: edit the port in Settings and the open window keeps sending to
    // the old one, with nothing on screen saying so.
    expect(proxyReachable([L('127.0.0.1', 8081)], at)).toBe(false);
  });

  it('stays true when the host widens to a wildcard, which still covers loopback', () => {
    // 127.0.0.1:8080 is still answered by a 0.0.0.0:8080 bind, so warning here would be
    // a false alarm on a change that cost the operator nothing.
    expect(proxyReachable([L('0.0.0.0', 8080)], at)).toBe(true);
  });

  it('is false when the host narrows from a wildcard to one LAN address', () => {
    expect(proxyReachable([L('192.168.1.10', 8080)], at)).toBe(false);
  });

  it('treats localhost and 127.0.0.1 as the same address', () => {
    expect(proxyReachable([L('localhost', 8080)], at)).toBe(true);
    expect(proxyReachable([L('127.0.0.1', 8080)], { host: 'localhost', port: 8080 })).toBe(true);
  });

  it('is false when the listener is stopped, disabled or deleted', () => {
    expect(proxyReachable([L('127.0.0.1', 8080, { running: false })], at)).toBe(false);
    expect(proxyReachable([], at)).toBe(false);
  });

  it('stays true when another listener is added in front of the one in use', () => {
    // `store.proxy` would now report the new listener as primary, but the open window is
    // still being served, so this must not be read as "the primary address changed".
    expect(proxyReachable([L('0.0.0.0', 9999), L('127.0.0.1', 8080)], at)).toBe(true);
  });

  it('compares ports as numbers, since the port input hands back a string', () => {
    expect(proxyReachable([L('127.0.0.1', '8080')], at)).toBe(true);
  });

  it('has nothing to strand when no browser was launched', () => {
    expect(proxyReachable([], null)).toBe(true);
  });
});

describe('whyNoListener', () => {
  it('says nothing while a listener is running', () => {
    expect(whyNoListener([L('127.0.0.1', 8080)], null)).toBeNull();
  });

  it('names the bind failure when there is one, since it is the most specific thing known', () => {
    const why = whyNoListener([L('127.0.0.1', 8080, { running: false })], '127.0.0.1:8080 in use');
    expect(why).toContain('in use');
  });

  it('distinguishes no listener at all from every listener disabled', () => {
    expect(whyNoListener([], null)).toMatch(/No proxy listener/);
    const off = [L('127.0.0.1', 8080, { enabled: false, running: false }), L('0.0.0.0', 8081, { enabled: false, running: false })];
    expect(whyNoListener(off, null)).toMatch(/2 of 2/);
  });

  it('points at the log when one is enabled but down, which is where the bind error went', () => {
    const why = whyNoListener([L('127.0.0.1', 8080, { running: false })], null);
    expect(why).toMatch(/not running/);
    expect(why).toMatch(/see the log/);
  });

  it('survives a missing list', () => {
    expect(whyNoListener(undefined, null)).toMatch(/No proxy listener/);
  });
});

describe('strandedMessage', () => {
  it('names the new address when the proxy moved', () => {
    const msg = strandedMessage({ host: '127.0.0.1', port: 8080 }, [L('127.0.0.1', 8081)]);
    expect(msg).toContain('127.0.0.1:8080');
    expect(msg).toContain('127.0.0.1:8081');
    expect(msg).toMatch(/reopen/i);
  });

  it('tells the operator to start the proxy again when nothing is up at all', () => {
    const msg = strandedMessage({ host: '127.0.0.1', port: 8080 }, []);
    expect(msg).toMatch(/Start the proxy again/);
    // Not "reopen the browser": there would be nothing to reopen it into.
    expect(msg).not.toMatch(/moved to/);
  });
});
