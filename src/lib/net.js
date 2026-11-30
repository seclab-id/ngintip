// Network helpers shared by Settings, the Topbar and the browser launch.

/** Only reachable from this machine (127.0.0.0/8, ::1, localhost). */
export function isLoopback(host = '') {
  const h = host.trim().toLowerCase().replace(/^\[|\]$/g, '');
  return h === 'localhost' || h === '::1' || /^127\./.test(h);
}

/** Bound to every interface, so it answers on loopback as well as on the LAN. The
 *  spellings are the backend's (`exposure_of` in commands.rs); an empty host is Rust's
 *  own wildcard, which `bind_proxy` treats the same way. */
export function isWildcard(host = '') {
  const h = host.trim().toLowerCase().replace(/^\[|\]$/g, '');
  return h === '0.0.0.0' || h === '::' || h === '';
}

/** The host to point a browser at for a listener bound to `host`. A wildcard bind has
 *  no address of its own, so the browser goes to loopback; anything else is already a
 *  real address and is used as typed. */
export function proxyHostFor(host = '') {
  return isWildcard(host) ? '127.0.0.1' : host.trim();
}

/** The `--proxy-server` value for a listener on `host:port`. */
export function proxyUrl(host, port) {
  return `http://${proxyHostFor(host)}:${port}`;
}

/** Whether a running listener in `listeners` would answer a browser that was launched
 *  against `proxy` ({ host, port }).
 *
 *  This is the question that matters after a listener is edited, and it is not the same
 *  as "is the address still the primary one". A browser pointed at 127.0.0.1:8080 keeps
 *  working when that listener is rebound to 0.0.0.0:8080, because a wildcard bind still
 *  covers loopback, and keeps working when a second listener is added in front of it.
 *  It dies when the port changes, when the host narrows from a wildcard to one LAN
 *  address, or when the listener is stopped or deleted. */
export function proxyReachable(listeners, proxy) {
  if (!proxy) return true; // nothing was launched; nothing to strand
  const want = proxyHostFor(proxy.host).toLowerCase();
  return (listeners ?? []).some((l) => {
    if (!l?.running || Number(l.port) !== Number(proxy.port)) return false;
    if (isWildcard(l.host)) return true; // answers on loopback and on every address
    const have = String(l.host ?? '').trim().toLowerCase();
    return have === want || (isLoopback(have) && isLoopback(want));
  });
}

/** Why a browser must not be launched into the proxy yet, or null when one is up.
 *
 *  Launching anyway gives a browser whose every page fails with
 *  ERR_PROXY_CONNECTION_FAILED, which reads as a broken app rather than as a missing
 *  listener, so each case says what to do instead. `error` is the last bind failure
 *  (store.proxyError), which is the most specific thing there is when it is set. */
export function whyNoListener(listeners, error) {
  const list = listeners ?? [];
  if (list.some((l) => l.running)) return null;
  if (error) return `The proxy is not listening: ${error}`;
  if (!list.length) return 'No proxy listener to send the browser through. Add one first.';
  if (list.every((l) => !l.enabled)) {
    const n = list.length;
    return `Every proxy listener is disabled (${n} of ${n}). Enable one first.`;
  }
  // `start_listeners` logs a bind failure and carries on rather than returning it, so
  // when a listener is enabled and still down the reason is in the log and not here.
  return 'The proxy listener is enabled but not running; the port may be in use (see the log). Start it first.';
}

/** What to tell the operator when a listener change has stranded an open browser.
 *  Chromium reads --proxy-server once at launch and offers no way to re-point it, so
 *  the window cannot be moved to the new address: it has to be replaced. */
export function strandedMessage(proxy, listeners) {
  const at = `${proxyHostFor(proxy.host)}:${proxy.port}`;
  const up = (listeners ?? []).find((l) => l.running);
  if (!up) return `The open browser sends through ${at}, which is no longer listening. Start the proxy again, or close the browser.`;
  return `The open browser still sends through ${at}. The proxy moved to ${proxyHostFor(up.host)}:${up.port} and a browser cannot be re-pointed while it runs, so reopen it.`;
}
