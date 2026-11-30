// Search across every Repeater tab, for when there are forty of them and the one you
// want is "the login request" rather than a name you remember.
//
// It answers "which tab", not "where in this tab": that second question is the find bar
// inside a pane (see find.js). So this reports the FIRST match per tab and stops, which
// is also what keeps it cheap enough to run on every keystroke over tabs holding whole
// request and response bodies.
//
// Pure, so the ranking and the snippets can be tested without mounting the view.

import { escapeLiteral } from './find.js';

/** How much context to show either side of a match in a result row. */
const PAD = 32;

/** Results past this are not worth drawing; refine the query instead. */
export const SEARCH_LIMIT = 50;

/**
 * Where a match can be, most identifying first. The order IS the ranking: a tab whose
 * name or target is what you typed should never sit below one that happens to have the
 * same bytes somewhere in a response body.
 *
 * A socket tab keeps its address in `url` and its frame in `payload`, so the same two
 * rows cover both kinds of tab and the labels stay honest for each.
 */
const FIELDS = [
  { where: 'name', of: (t) => t.name },
  { where: 'group', of: (t) => t.group },
  { where: 'target', of: (t) => (t.kind === 'ws' ? t.url : t.target) },
  { where: 'note', of: (t) => t.note },
  { where: 'request', of: (t) => (t.kind === 'ws' ? t.payload : t.raw) },
  // Only the response the tab is holding right now. A tab reopened from a project has
  // none until it is sent or its history is opened, and loading every tab's history to
  // search it would turn a keystroke into disk reads. `searchScope` says this out loud
  // so the panel can tell the operator rather than let them assume.
  { where: 'response', of: (t) => t.response?.responseRaw },
];

/** What a search covers, for the panel to show. Keep it in step with FIELDS. */
export const searchScope = 'name, group, target, note, request, and a response already loaded';

/**
 * Cut a one-line snippet around a match.
 *
 * `before`/`hit`/`after` come back as three plain strings rather than one marked-up
 * one, so the caller renders them through Svelte's own escaping and nothing here ever
 * builds HTML out of captured traffic. That is the lesson of GHSA-2jqg-rmx7-f4g4, and
 * these strings come from exactly the same place: a message somebody else wrote.
 */
function snippet(text, at, len, pad = PAD) {
  const from = Math.max(0, at - pad);
  const to = Math.min(text.length, at + len + pad);
  // A request is mostly newlines; a result row is one line. Flatten each piece on its
  // own, because flattening the whole window first would move the match offsets.
  const flat = (s) => s.replace(/\s+/g, ' ');
  return {
    before: (from > 0 ? '…' : '') + flat(text.slice(from, at)),
    hit: flat(text.slice(at, at + len)),
    after: flat(text.slice(at + len, to)) + (to < text.length ? '…' : ''),
  };
}

/** The first field of one tab that matches, or null. */
function firstHit(tab, re) {
  for (let rank = 0; rank < FIELDS.length; rank++) {
    const { where, of } = FIELDS[rank];
    const text = of(tab);
    if (!text) continue;
    // A non-global regex always scans from 0 and keeps no lastIndex, so one regex is
    // safe to reuse across every field and every tab.
    const m = re.exec(String(text));
    if (!m) continue;
    return {
      id: tab.id,
      name: tab.name,
      group: tab.group || '',
      kind: tab.kind === 'ws' ? 'ws' : 'http',
      where,
      rank,
      ...snippet(String(text), m.index, m[0].length),
    };
  }
  return null;
}

/**
 * Tabs matching `query`, best first. Case-insensitive, and the query is literal text:
 * a `?` or a `.` in a URL is itself, not a regex.
 *
 * Returns [{ id, name, group, kind, where, rank, before, hit, after }].
 */
export function searchTabs(tabs, query, { limit = SEARCH_LIMIT } = {}) {
  const q = String(query ?? '').trim();
  if (!q) return [];
  let re;
  try {
    re = new RegExp(escapeLiteral(q), 'i');
  } catch {
    return []; // escapeLiteral makes this unreachable; a thrown regex must not blank the view
  }
  const hits = [];
  for (const tab of tabs ?? []) {
    const hit = firstHit(tab, re);
    if (hit) hits.push(hit);
  }
  // Sort is stable in every engine this runs on, so tabs that matched the same kind of
  // field stay in tab-bar order and the list does not reshuffle as you type.
  hits.sort((a, b) => a.rank - b.rank);
  return hits.slice(0, limit);
}
