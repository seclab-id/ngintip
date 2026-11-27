// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { highlightBody, highlightHttp } from './highlight.js';

// The editor overlay relies on highlighting never changing the text itself.
const text = (html) =>
  html
    .replace(/<[^>]+>/g, '')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');

describe('highlightHttp', () => {
  const samples = [
    'GET /a?b=<c>&d HTTP/1.1\nHost: x\nCookie: a=b; c=d\n\n{"k": [1, true, null, "s\\"q"]}',
    'HTTP/1.1 404 Not Found\nContent-Type: text/html\n\n<p class="x">a & b</p>',
    'weird first line\nno-colon-header\n\nplain body',
    'POST / HTTP/1.1\n\n',
    'GET"\tonmouseover="alert(1) /x HTTP/1.1\nHost: x',
  ];

  it.each(samples)('keeps the characters of %#', (raw) => {
    expect(text(highlightHttp(raw))).toBe(raw);
  });

  it('escapes markup from the message', () => {
    const html = highlightHttp('HTTP/1.1 200 OK\n\n<script>alert(1)</script>');
    expect(html).not.toContain('<script>');
    expect(html).toContain('&lt;');
  });

  it('colours status and method', () => {
    expect(highlightHttp('HTTP/1.1 503 Busy')).toContain('s-5xx');
    expect(highlightHttp('DELETE /x HTTP/1.1')).toContain('m-delete');
  });

  it('leaves a method off the palette uncoloured, but still a method', () => {
    const html = highlightHttp('PROPFIND /x HTTP/1.1');
    expect(html).toContain('class="hl-method"');
    expect(html).toContain('>PROPFIND</span>');
  });

  it('marks JSON keys and values', () => {
    const html = highlightBody('{"a": 1, "b": "x", "c": false}');
    expect(html).toContain('<span class="hl-key">"a"</span>');
    expect(html).toContain('<span class="hl-num">1</span>');
    expect(html).toContain('<span class="hl-str">"x"</span>');
    expect(html).toContain('<span class="hl-lit">false</span>');
  });

  it('skips colouring past the limit but honours a higher one', () => {
    // A JSON body just over the default 200 KB cap: not coloured by default...
    const big = '{"k":"' + 'a'.repeat(210_000) + '"}';
    expect(highlightBody(big)).not.toContain('hl-');
    // ...but coloured when the caller (the read-only viewer) raises the limit.
    expect(highlightBody(big, 2_000_000)).toContain('hl-key');
    // highlightHttp forwards the limit to the body.
    const msg = 'HTTP/1.1 200 OK\nContent-Type: application/json\n\n' + big;
    expect(highlightHttp(msg)).not.toContain('hl-key');
    expect(highlightHttp(msg, 2_000_000)).toContain('hl-key');
  });
});

// GHSA-2jqg-rmx7-f4g4. The method was interpolated into a class attribute and `esc`
// leaves quotes alone, so `GET"\tonmouseover="alert(1)` closed the attribute and opened
// an event handler: a tab is whitespace to an HTML parser but is not a space to
// `split(' ')`. This output goes through `{@html}` in a webview with no CSP where any
// script can reach `invoke`, so it was a path from a project file somebody else built to
// a native call on the machine that opened it.
//
// These tests parse the result with a real HTML parser instead of matching strings,
// because the bug was entirely about how a parser reads an attribute, and they check the
// invariant rather than the one payload: the only attribute this module may emit is a
// class, and every class name is drawn from the stylesheet.
describe('a hostile message cannot become markup', () => {
  const elements = (html) => [
    ...new DOMParser().parseFromString(`<pre>${html}</pre>`, 'text/html').querySelectorAll('*'),
  ];

  const attributes = (html) =>
    elements(html).flatMap((el) => [...el.attributes].map((a) => `${el.tagName.toLowerCase()}[${a.name}="${a.value}"]`));

  // Whitespace an HTML parser accepts between attributes, none of which `split(' ')` sees.
  const hostile = [
    'GET"\tonmouseover="alert(1) /x HTTP/1.1\nHost: x',
    'GET"\fonmouseover="alert(1) /x HTTP/1.1',
    'GET"\ronmouseover="alert(1) /x HTTP/1.1',
    "GET'\tonmouseover='alert(1) /x HTTP/1.1",
    'GET"/onmouseover="alert(1) /x HTTP/1.1',
    'GET\tonmouseover=alert(1) /x HTTP/1.1',
    '<img src=x onerror=alert(1)> /x HTTP/1.1',
    'GET /x"\tonmouseover="alert(1) HTTP/1.1',
    'HTTP/1.1 200"\tonmouseover="alert(1) OK',
    'HTTP/1.1 200 OK\nHost"\tonmouseover="alert(1): x',
    'HTTP/1.1 200 OK\nX: "\tonmouseover="alert(1)',
  ];

  it.each(hostile)('emits nothing but known classes for %j', (line) => {
    for (const attr of attributes(highlightHttp(line))) {
      expect(attr, line).toMatch(/^span\[class="[a-z0-9 -]+"\]$/);
    }
  });

  it.each(hostile)('adds no element, and shows the payload as text, for %j', (line) => {
    const html = highlightHttp(line);
    for (const el of elements(html)) {
      expect(['html', 'head', 'body', 'pre', 'span'], line).toContain(el.tagName.toLowerCase());
    }
    // The payload is meant to be on screen: it is what the message said, and the viewer
    // shows messages. The test is that it is *text*. Text the parser reads as markup
    // disappears from textContent, which is why this is the assertion rather than
    // searching the output for `onmouseover`.
    const [pre] = elements(html).filter((el) => el.tagName.toLowerCase() === 'pre');
    // A carriage return is folded into a newline by the parser's input preprocessing,
    // before any of this output is read. That is the parser, not the highlighter.
    expect(pre.textContent, line).toBe(line.replace(/\r/g, '\n'));
  });

  it('keeps quotes out of attributes in a body too', () => {
    // The markup tokeniser puts the quotes of an attribute value back on screen. That is
    // safe only because they land in a text node, so prove they do.
    const source = '<a href="x" onmouseover="alert(1)">hi</a>';
    const body = highlightBody(source);
    for (const attr of attributes(body)) {
      expect(attr).toMatch(/^span\[class="[a-z0-9 -]+"\]$/);
    }
    const [pre] = elements(body).filter((el) => el.tagName.toLowerCase() === 'pre');
    expect(pre.textContent).toBe(source);
  });
});
