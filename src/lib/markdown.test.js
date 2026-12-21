// The note renderer. The formatting cases matter, but the injection cases are the
// reason this file exists: its output goes through `{@html}`, the app has no CSP, and a
// note in a proxy tool regularly holds a payload copied straight out of a response.
import { describe, expect, it } from 'vitest';
import { MD_LIMIT, renderMarkdown, safeHref } from './markdown.js';

const md = (s) => renderMarkdown(s);

describe('markdown: nothing user-written becomes an element', () => {
  it('renders a saved XSS payload as text', () => {
    const html = md('found it: <img src=x onerror=alert(1)>');
    expect(html).not.toContain('<img');
    expect(html).toContain('&lt;img src=x onerror=alert(1)&gt;');
  });

  it('escapes a script tag, open or closing', () => {
    const html = md('<script>alert(document.cookie)</script>');
    expect(html).not.toContain('<script');
    expect(html).not.toContain('</script>');
    expect(html).toContain('&lt;script&gt;');
  });

  it('keeps quotes out of attribute position', () => {
    // The classic break-out: a quote meant to end href and start a new attribute. It
    // may well appear in the output as visible text - that is the point, nothing is
    // swallowed - but never with a live quote around it.
    const html = md('[x](https://a.test/"onmouseover="alert(1))');
    expect(html).not.toContain('onmouseover="');
    expect(html).not.toContain('onmouseover=\'');
    expect(html).toContain('&quot;onmouseover=&quot;');
    // The only unescaped quotes in the result are the ones this renderer writes.
    expect(html.replace(/(?:href|rel|type|class)="[^"]*"/g, '')).not.toContain('"');
  });

  it('does not let a payload inside a code span escape', () => {
    const html = md('try `"><svg onload=alert(1)>` next');
    expect(html).not.toContain('<svg');
    expect(html).toContain('<code>&quot;&gt;&lt;svg onload=alert(1)&gt;</code>');
  });

  it('does not let a payload inside a fenced block escape', () => {
    const html = md('```\n<iframe src=javascript:alert(1)></iframe>\n```');
    expect(html).not.toContain('<iframe');
    expect(html).toContain('&lt;iframe src=javascript:alert(1)&gt;');
  });

  it('refuses a javascript: link and keeps the source visible as text', () => {
    // Both forms: with parens in the URL and without, since the URL pattern accepts
    // balanced parens. Neither becomes a link, and neither loses what was written -
    // a payload in a note is usually there on purpose.
    for (const src of ['[click me](javascript:alert(1))', '[click me](javascript:alert)']) {
      const html = md(src);
      expect(html).not.toContain('<a ');
      expect(html).not.toContain('href');
      expect(html).toContain('click me');
      expect(html).toContain('javascript:alert');
    }
  });

  it('refuses data:, file:, vbscript: and a protocol-relative URL', () => {
    for (const url of ['data:text/html,<script>alert(1)</script>', 'file:///etc/passwd', 'vbscript:msgbox', '//evil.test/x']) {
      expect(safeHref(url)).toBe(null);
      const html = md(`[x](${url})`);
      expect(html).not.toContain('<a ');
      expect(html).not.toContain('<script');
    }
  });

  it('ignores a case-mangled or padded javascript: scheme', () => {
    for (const url of ['JaVaScRiPt:alert(1)', '  javascript:alert(1)', 'java\tscript:alert(1)']) {
      expect(safeHref(url)).toBe(null);
    }
  });

  it('accepts http and https, and nothing else the opener would refuse', () => {
    expect(safeHref('https://seclab.id/x?a=1&b=2')).toBe('https://seclab.id/x?a=1&b=2');
    expect(safeHref('http://127.0.0.1:8080/')).toBe('http://127.0.0.1:8080/');
    // The Rust side opens http(s) only, so linking anything else shows a reader a link
    // that does nothing when clicked. mailto: used to be exactly that.
    expect(safeHref('mailto:someone@example.test')).toBe(null);
    expect(md('<mailto:someone@example.test>')).not.toContain('<a ');
  });

  it('cannot be fooled by a forged placeholder sentinel', () => {
    // The internal parking slots use U+0000, which is stripped from the source first.
    const html = md('\u00000\u0000 and `real`');
    expect(html).toContain('<code>real</code>');
    expect(html).not.toContain('\u0000');
  });

  it('leaves an image as a plain link, never an <img> that fetches', () => {
    // A note full of remote images would leak which notes you opened, and when.
    const html = md('![shot](https://evil.test/track.png)');
    expect(html).not.toContain('<img');
    expect(html).toContain('<a href="https://evil.test/track.png"');
  });
});

describe('markdown: formatting', () => {
  it('renders headings', () => {
    expect(md('# One')).toBe('<h1>One</h1>');
    expect(md('### Three')).toBe('<h3>Three</h3>');
    expect(md('#NotAHeading')).toContain('<p>#NotAHeading</p>');
  });

  it('renders emphasis, including bold inside italic', () => {
    expect(md('**bold**')).toBe('<p><strong>bold</strong></p>');
    expect(md('*italic*')).toBe('<p><em>italic</em></p>');
    expect(md('_italic_')).toBe('<p><em>italic</em></p>');
    expect(md('~~gone~~')).toBe('<p><del>gone</del></p>');
    expect(md('***both***')).toBe('<p><strong><em>both</em></strong></p>');
  });

  it('leaves snake_case and a bare asterisk alone', () => {
    // Pentest notes are full of identifiers; turning them into italics would be worse
    // than not supporting emphasis at all.
    expect(md('user_id and session_token')).toBe('<p>user_id and session_token</p>');
    expect(md('2 * 3 * 4')).toBe('<p>2 * 3 * 4</p>');
  });

  it('renders a fenced block with its language as a class', () => {
    const html = md('```http\nGET / HTTP/1.1\n```');
    expect(html).toContain('class="md-lang-http"');
    expect(html).toContain('GET / HTTP/1.1');
  });

  it('keeps an unterminated fence instead of dropping the text', () => {
    expect(md('```\nstill here')).toContain('still here');
  });

  it('renders nested lists', () => {
    const html = md('- a\n  - b\n- c');
    expect(html).toBe('<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul>');
  });

  it('renders an ordered list', () => {
    expect(md('1. one\n2. two')).toBe('<ol><li>one</li><li>two</li></ol>');
  });

  it('renders task lists as read-only checkboxes', () => {
    const html = md('- [ ] todo\n- [x] done');
    expect(html).toContain('<input type="checkbox" disabled /> todo');
    expect(html).toContain('<input type="checkbox" disabled checked /> done');
  });

  it('renders a blockquote, with markdown inside it', () => {
    expect(md('> **note**')).toBe('<blockquote><p><strong>note</strong></p></blockquote>');
  });

  it('renders a table with alignment', () => {
    const html = md('| a | b |\n| :-- | --: |\n| 1 | 2 |');
    expect(html).toContain('<th class="md-l">a</th>');
    expect(html).toContain('<th class="md-r">b</th>');
    expect(html).toContain('<td class="md-l">1</td>');
  });

  it('needs the delimiter row before treating pipes as a table', () => {
    // Notes hold raw lines with pipes in them (shell, payloads); those are not tables.
    expect(md('cat /etc/passwd | grep root')).toBe('<p>cat /etc/passwd | grep root</p>');
  });

  it('renders a rule', () => {
    expect(md('---')).toBe('<hr />');
  });

  it('joins a wrapped paragraph and honours a hard break', () => {
    expect(md('one\ntwo')).toBe('<p>one two</p>');
    expect(md('one  \ntwo')).toBe('<p>one<br />two</p>');
  });

  it('autolinks a bare URL', () => {
    expect(md('see https://seclab.id now')).toContain('<a href="https://seclab.id"');
  });

  it('is empty for empty or blank input', () => {
    expect(md('')).toBe('');
    expect(md(null)).toBe('');
    expect(md('   \n\n  ')).toBe('');
  });

  it('survives pathological input without hanging or overflowing the stack', () => {
    // Found by a stress run, not by imagination: 5k `>` recursed once per level and
    // blew the stack, and unbounded lazy inline patterns made 10k brackets quadratic.
    // A note in this app can hold any payload, so none of this may take the view down.
    const cases = [
      '>'.repeat(5000), // was: RangeError: Maximum call stack size exceeded
      '['.repeat(10000) + ']'.repeat(10000), // was: 87 ms, growing quadratically
      '*'.repeat(50000),
      '**a'.repeat(20000),
      '`a'.repeat(20000),
      '~~a'.repeat(20000),
      '_a'.repeat(20000),
      '[a]('.repeat(10000),
      '```\nx\n'.repeat(1000),
      Array.from({ length: 2000 }, (_, i) => ' '.repeat(i % 40) + '- x').join('\n'),
    ];
    for (const src of cases) {
      expect(() => md(src)).not.toThrow();
    }
  });

  // The hang this guards against was not an expensive render, it was no progress at all:
  // one line that `startsBlock` called a block opener and no branch would consume left
  // the index where it was, forever, while the output array grew. A note is rendered as
  // it is typed and again when a project is opened, so one such line in a pasted response
  // body took the window with it. Each of these is a fence whose info string the fence
  // branch used to reject: text out of live traffic, not a crafted payload.
  //
  // Three things keep these from hanging, and they are worth telling apart.
  //
  // `startsBlock` and the fence branch now share ONE pattern, so they cannot disagree
  // about whether a line opens a block; replacing it with the old narrower one fails this
  // file (in the language test below) rather than wedging the runner, which was checked.
  // Behind that, the guard in the paragraph branch cannot leave the index where it found
  // it. Behind THAT, the backstop at the top of the loop consumes a line that came back
  // round untouched, so a branch that drifts the same way later renders a note oddly
  // instead of freezing the window.
  //
  // The last two are NOT testable from in here: a synchronous loop never yields, so
  // vitest's timeout never gets a turn and the run hangs instead of failing. They were
  // verified in a separate process with a hard kill, by putting both 0.5.0 mistakes back
  // (the loose `startsBlock`, the strict fence branch) and deleting the paragraph guard:
  // on the note below that build hangs until the heap dies without the backstop, and with
  // it returns `<p>x</p><p></p><p>```js title</p>` in a millisecond. One empty paragraph
  // is the whole cost of the net.
  //
  // These cases stay as the record of the text that used to reach it: response bodies,
  // not crafted payloads.
  it('always consumes the line it was handed', () => {
    const lines = [
      // Reported against 0.5.0, where this froze the window on the first Preview click:
      // the output of `print("x\n```js title")`, pasted into a note and saved.
      ['```js title', 'fence'],
      ['```hello world', 'fence'],
      ['```<?php', 'fence'],
      ['```json schema=1', 'fence'],
      ['``` {highlight: [1,2]}', 'fence'],
      ['~~~x y', 'fence'],
      ['~~~ not a language either', 'fence'],
      ['```c++ and more', 'fence'],
      // The one that is NOT a fence, and should not be: CommonMark forbids a backtick in
      // a backtick fence's info string, so this is a paragraph holding an inline code
      // span. It is in this list because it is the line the hang was verified on.
      ['```a`b', 'text'],
    ];
    for (const [line, shape] of lines) {
      // Not `not.toThrow`: `renderMarkdown` catches, so that would pass on a renderer that
      // threw on every one of these. The fallback has a class of its own precisely so this
      // file can tell the two apart.
      expect(md(line), line).not.toContain('md-raw');
      const around = md(`before\n${line}\nafter`);
      expect(around, line).not.toContain('md-raw');
      if (shape === 'fence') expect(around, line).toContain('<pre class="md-pre">');
      else expect(around, line).toContain('<code>');
      // And the text is still there, rather than swallowed to make the loop move on.
      expect(around, line).toContain('after');
    }
  });

  // Reported against 0.5.0: pasted into a note, saved, and the first Preview click froze
  // the window. Kept as the whole note rather than only the line, because the report's own
  // steps are the thing that has to stop happening.
  it('renders the note from the freeze report', () => {
    const html = md('x\n```js title');
    expect(html).toContain('<p>x</p>');
    expect(html).toContain('class="md-lang-js"');
  });

  // Same ending as the hang above, by a different route, and found by fuzzing for it.
  // A list whose FIRST item is indented and whose next one is not closed every open level,
  // left the stack empty, and the line after read `.tag` off `undefined`. The throw lands
  // in the `$derived` that renders the preview, with no boundary around it, so it takes
  // the Organizer pane rather than the one note. Two spaces in front of a bullet is what a
  // list pasted out of a response body looks like, so this was not exotic: 1870 of the
  // fuzz corpus's notes reached it.
  it('keeps list markup balanced however the indentation jumps', () => {
    const cases = [
      '  - a\n- b', // was: TypeError: Cannot read properties of undefined (reading 'tag')
      '  1. a\n2. b',
      '\t- a\n- b',
      '   * x\n* y',
      '  - a\n  - b\n- c',
      '  - a\n1. b', // and with the marker changing at the same time
      '    - deep\n  - less\n- none',
      '- a\n  - b\n- c', // the ordinary case, which must still nest
      '  - a\n\n  - b\n- c',
    ];
    for (const src of cases) {
      const html = md(src);
      // `renderMarkdown` catches, so a throw here no longer surfaces as one: it surfaces
      // as the plain-text fallback. Checking for real list markup is therefore how this
      // file still sees a crash at all, and it is why the fallback carries a class of its
      // own. Asserting `not.toThrow` would pass with the bug back in; this was checked.
      expect(html, src).not.toContain('md-raw');
      expect(html, src).toMatch(/<(?:ul|ol)>/);
      // Balanced AND correctly ordered: walk the tags this renderer emits and check every
      // close matches the innermost open one. A crash is not the only bad end here; a
      // stray `</ul>` would escape into the pane's own markup through `{@html}`.
      const open = [];
      for (const [, slash, tag] of html.matchAll(/<(\/?)(ul|ol|li|blockquote|pre)\b[^>]*>/g)) {
        if (slash) expect(open.pop(), `${src} -> ${html}`).toBe(tag);
        else open.push(tag);
      }
      expect(open, `${src} -> ${html}`).toEqual([]);
      // And no item was dropped to make the structure work out.
      for (const word of src.match(/[a-z]+/g) ?? []) expect(html, src).toContain(word);
    }
  });

  it('takes the language from the first word of the info string, and only when it is one', () => {
    expect(md('```js\nx\n```')).toContain('class="md-lang-js"');
    expect(md('```JSON\nx\n```')).toContain('class="md-lang-json"');
    expect(md('```c#\nx\n```')).toContain('class="md-lang-c#"');
    // One word, so a class attribute never turns into several classes. `hello` is a
    // perfectly good word, so ```` ```hello world ```` does get `md-lang-hello`, the same
    // way ```` ```js extra stuff ```` gets `md-lang-js`.
    expect(md('```js extra stuff\nx\n```')).toContain('class="md-lang-js"');
    expect(md('```hello world\nx\n```')).toContain('class="md-lang-hello"');
    // A first word that is not class-shaped names no language at all.
    expect(md('``` {highlight: [1,2]}\nx\n```')).not.toContain('md-lang-');
    expect(md('```"><script>\nx\n```')).not.toContain('md-lang-');
    expect(md('```"><script>\nx\n```')).not.toContain('<script>');
    // Still a code block whichever way the info string went.
    expect(md('``` {highlight: [1,2]}\nx\n```')).toContain('<pre class="md-pre">');
  });

  it('caps blockquote nesting instead of recursing per level', () => {
    const html = md(`${'>'.repeat(20)} deep`);
    const depth = (html.match(/<blockquote>/g) ?? []).length;
    expect(depth).toBeLessThanOrEqual(8);
    expect(html).toContain('deep'); // and the text is still there
  });

  it('falls back to preformatted text for a giant note', () => {
    const html = md('#'.repeat(MD_LIMIT + 1));
    expect(html.startsWith('<pre class="md-raw">')).toBe(true);
  });
});
