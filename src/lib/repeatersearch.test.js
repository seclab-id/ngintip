import { describe, expect, it } from 'vitest';
import { searchTabs, SEARCH_LIMIT } from './repeatersearch.js';

const tab = (id, fields = {}) => ({
  id,
  name: String(id),
  group: '',
  target: 'https://example.com',
  raw: 'GET / HTTP/1.1\nHost: example.com\n\n',
  note: '',
  response: null,
  kind: 'http',
  ...fields,
});

describe('searchTabs', () => {
  it('finds a tab by what is in its request, not just by its name', () => {
    // The case the feature exists for: the name says nothing, the request says everything.
    const tabs = [
      tab(1, { name: '1', raw: 'GET /health HTTP/1.1\nHost: a\n\n' }),
      tab(2, { name: '2', raw: 'POST /api/login HTTP/1.1\nHost: a\n\nuser=admin' }),
    ];
    const hits = searchTabs(tabs, 'login');
    expect(hits.map((h) => h.id)).toEqual([2]);
    expect(hits[0].where).toBe('request');
  });

  it('puts the tab that is named after the query above one that merely contains it', () => {
    const tabs = [
      tab(1, { name: 'health', raw: 'GET / HTTP/1.1\n\nlogin failed here' }),
      tab(2, { name: 'login' }),
    ];
    expect(searchTabs(tabs, 'login').map((h) => [h.id, h.where])).toEqual([
      [2, 'name'],
      [1, 'request'],
    ]);
  });

  it('keeps tab order among equally good matches, so the list does not reshuffle', () => {
    const tabs = [tab(7, { name: 'login-a' }), tab(3, { name: 'login-b' }), tab(9, { name: 'login-c' })];
    expect(searchTabs(tabs, 'login').map((h) => h.id)).toEqual([7, 3, 9]);
  });

  it('searches a socket tab by its address and its frame', () => {
    const tabs = [tab(1, { kind: 'ws', url: 'wss://chat.example/socket', payload: '{"op":"subscribe"}', raw: '', target: '' })];
    expect(searchTabs(tabs, 'chat.example')[0].where).toBe('target');
    expect(searchTabs(tabs, 'subscribe')[0].where).toBe('request');
  });

  it('searches a response the tab is holding, and reports it as such', () => {
    const tabs = [tab(1, { response: { responseRaw: 'HTTP/1.1 500\n\nstack trace: NullPointer' } })];
    const hits = searchTabs(tabs, 'nullpointer');
    expect(hits[0].where).toBe('response');
  });

  it('matches without regard to case, and takes the query as literal text', () => {
    const tabs = [tab(1, { target: 'https://example.com/a.b?c=1' })];
    expect(searchTabs(tabs, 'EXAMPLE.COM')).toHaveLength(1);
    // `a.b` is a literal, so it must not match `axb`, and `?` must not blow up.
    expect(searchTabs([tab(1, { target: 'https://axb.test' })], 'a.b')).toHaveLength(0);
    expect(searchTabs(tabs, 'c=1')).toHaveLength(1);
    expect(() => searchTabs(tabs, '(')).not.toThrow();
    expect(searchTabs([tab(1, { name: 'a(b' })], '(')).toHaveLength(1);
  });

  it('returns nothing for an empty or blank query', () => {
    const tabs = [tab(1)];
    for (const q of ['', '   ', null, undefined]) expect(searchTabs(tabs, q), String(q)).toEqual([]);
  });

  it('survives tabs with missing fields and a missing tab list', () => {
    expect(searchTabs(undefined, 'x')).toEqual([]);
    expect(searchTabs([{ id: 1, name: 'only-a-name' }], 'only')).toHaveLength(1);
    expect(searchTabs([{ id: 1 }], 'x')).toEqual([]);
  });

  it('caps how many results it hands back', () => {
    const tabs = Array.from({ length: SEARCH_LIMIT + 20 }, (_, i) => tab(i, { name: `login-${i}` }));
    expect(searchTabs(tabs, 'login')).toHaveLength(SEARCH_LIMIT);
    expect(searchTabs(tabs, 'login', { limit: 3 })).toHaveLength(3);
  });

  describe('the snippet', () => {
    it('is one line, with the match split out for the caller to mark', () => {
      const tabs = [tab(1, { raw: 'POST /api/login HTTP/1.1\nHost: a\nAuthorization: Bearer xyz\n\nuser=admin' })];
      const [hit] = searchTabs(tabs, 'Bearer');
      expect(hit.hit).toBe('Bearer');
      // Newlines collapsed: a result row is one line.
      expect(`${hit.before}${hit.hit}${hit.after}`).not.toMatch(/\n/);
      expect(hit.before).toContain('Authorization');
      expect(hit.after).toContain('xyz');
    });

    it('preserves the matched text exactly, whatever its case', () => {
      const [hit] = searchTabs([tab(1, { raw: 'GET /X-Secret HTTP/1.1\n\n' })], 'x-secret');
      expect(hit.hit).toBe('X-Secret');
    });

    it('marks where it cut, and does not when there was nothing to cut', () => {
      const long = `${'a'.repeat(200)}NEEDLE${'b'.repeat(200)}`;
      const [cut] = searchTabs([tab(1, { raw: long })], 'needle');
      expect(cut.before.startsWith('…')).toBe(true);
      expect(cut.after.endsWith('…')).toBe(true);

      const [whole] = searchTabs([tab(1, { name: 'NEEDLE' })], 'needle');
      expect(whole.before).toBe('');
      expect(whole.after).toBe('');
    });

    it('does not turn a payload into markup', () => {
      // The snippet is three plain strings; nothing here builds HTML out of a message.
      // See GHSA-2jqg-rmx7-f4g4 for why that is written down rather than assumed.
      const payload = '<img src=x onerror=alert(1)>';
      const [hit] = searchTabs([tab(1, { raw: `GET /?q=${payload} HTTP/1.1\n\n` })], 'onerror');
      expect(hit.hit).toBe('onerror');
      expect(`${hit.before}${hit.hit}${hit.after}`).toContain('<img src=x onerror=alert(1)>');
      for (const part of [hit.before, hit.hit, hit.after]) expect(part).not.toContain('<mark>');
    });
  });
});
