// "Copy as cURL" for a raw request as shown in the viewers.
import { splitMessage } from './message.js';

/** POSIX shell single-quoting.
 *
 *  Which shell this is for matters, because the app ships on Windows too. `sh`, `bash`,
 *  `zsh` and PowerShell all treat `'...'` as a literal, so a copied command is inert
 *  there. `cmd.exe` does not quote with single quotes at all and still splits on `&`,
 *  `|` and `^`, so a command copied into `cmd` is only as safe as the traffic it came
 *  from. Closing that needs either a second quoting style and a way to know where the
 *  command is going, or a note in the UI; neither is here. */
export function shellQuote(s) {
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

const PLACEHOLDER = /^\[binary body: \d+ bytes\]$/;

/**
 * curl command for `raw` ("METHOD target VERSION\nheaders\n\nbody").
 * `origin` (e.g. https://example.com) completes origin-form targets.
 */
export function toCurl(raw, origin) {
  const { head, body } = splitMessage(raw.replace(/\r\n/g, '\n'));
  const [start, ...lines] = head.split('\n');
  const [method = 'GET', target = '/'] = start.trim().split(/\s+/);
  const url = /^https?:\/\//i.test(target) ? target : `${origin.replace(/\/$/, '')}${target}`;

  const parts = ['curl', '-sk', '-i'];
  const headers = lines.filter((l) => l.includes(':'));
  // curl sets these itself (and would get Content-Length wrong after edits).
  const skip = /^(content-length|connection|proxy-connection):/i;
  // Viewer notes (e.g. "[Intip: body … truncated]") aren't part of the request.
  const data = body.replace(/\n\n\[Intip: [^\n]*\]$/, '');
  const hasBody = data.length > 0 && !PLACEHOLDER.test(data.trim());

  // Quoted like everything else here, and for the same reason. The method comes off the
  // request line of captured traffic, and RFC 7230 lets a token hold `` ` ``, `$`, `|`
  // and `;`, so a page behind the proxy can choose it with one `fetch` and the operator
  // pastes the result into a shell. `$IFS` even supplies the space the start line cannot
  // contain. Same shape as GHSA-8gjv-9rx3-7232, one sink further along: there the shell
  // was ours, here it is the operator's own.
  if (method !== (hasBody ? 'POST' : 'GET')) parts.push('-X', shellQuote(method));
  if (headers.some((h) => /^accept-encoding:/i.test(h))) parts.push('--compressed');
  for (const h of headers) {
    if (!skip.test(h)) parts.push('-H', shellQuote(h.replace(/^([^:]+):\s*/, '$1: ')));
  }
  if (hasBody) parts.push('--data-binary', shellQuote(data));
  parts.push(shellQuote(url));
  return parts.join(' ');
}
