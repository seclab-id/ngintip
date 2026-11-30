// @vitest-environment jsdom
// Proxy listeners are per project: creating or opening a project must adopt that
// project's set, not leave the previous project's listeners running. The rules live in
// the backend (commands.rs); what is pinned here is that the UI actually asks for the
// swap on every project switch and shows what comes back.
import { beforeEach, describe, expect, it, vi } from 'vitest';

const ONE = [{ id: 'default', host: '127.0.0.1', port: 8080, enabled: true, running: true }];
const THREE = [
  ...ONE,
  { id: 'lan', host: '0.0.0.0', port: 8081, enabled: true, running: true },
  { id: 'alt', host: '127.0.0.1', port: 8082, enabled: true, running: true },
];

let calls;
let args; // the last argument object per command, for asserting what was asked for
let listeners; // what the backend would report after a sync
let syncFails;

const backend = {
  list_listeners: () => listeners,
  start_listeners: () => listeners,
  stop_listeners: () => listeners,
  add_listener: () => listeners,
  update_listener: () => listeners,
  set_listener_enabled: () => listeners,
  remove_listener: () => listeners,
  launch_browser: () => null,
  browser_running: () => true,
  sync_listeners: () => {
    if (syncFails) throw 'bind failed: port in use';
    return listeners;
  },
  blank_project: () => ({ name: 'scratch', path: '' }),
  open_project: () => ({ name: 'target-b', path: '/tmp/target-b.ngintip' }),
  get_config: () => ({ listeners, hostOverrides: [] }),
  get_scope: () => [],
  get_rules: () => [],
  list_flows: () => [],
  logs: () => [],
  organizer_state: () => ({ rev: 0, collections: [], activeId: null }),
};

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (cmd, a) => {
    calls.push(cmd);
    args[cmd] = a ?? {};
    return (backend[cmd] ?? (() => null))(a ?? {});
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(async () => '/tmp/target-b.ngintip'),
  save: vi.fn(),
}));

const { store } = await import('./store.svelte.js');

beforeEach(() => {
  calls = [];
  args = {};
  syncFails = false;
  listeners = THREE;
  store.listeners = THREE;
  store.proxyError = '';
  store.browser = { ...store.browser, exists: true, path: '/tmp/chrome', opened: false, proxy: null };
  store.notice = null;
  store.view = 'history';
  store.settingsSection = null;
});

describe('listeners follow the project', () => {
  it('adopts the new project’s single listener instead of carrying three over', async () => {
    expect(store.listeners).toHaveLength(3);
    // What the backend reports for a brand-new project: the default set, one listener.
    listeners = ONE;

    await store.blankProject();

    expect(calls).toContain('sync_listeners');
    expect(store.listeners).toEqual(ONE);
  });

  it('adopts the opened project’s set', async () => {
    listeners = ONE;
    await store.openProject(); // the file dialog is mocked to pick target-b

    expect(calls).toContain('sync_listeners');
    expect(store.listeners).toEqual(ONE);
  });

  it('asks for the swap after the project is open, not before', async () => {
    listeners = ONE;
    await store.blankProject();

    const project = calls.indexOf('blank_project');
    const sync = calls.indexOf('sync_listeners');
    expect(project).toBeGreaterThanOrEqual(0);
    // The backend reads the set out of the open project's store, so the project has to
    // be switched first or it would answer from the previous one.
    expect(sync).toBeGreaterThan(project);
  });

  it('falls back to the reported state and surfaces the error when a bind fails', async () => {
    syncFails = true;
    listeners = ONE;

    await store.blankProject();

    expect(store.proxyError).toContain('bind failed');
    // Still shows reality (what list_listeners reports) rather than going blank.
    expect(store.listeners).toEqual(ONE);
  });
});

// A browser is launched with --proxy-server and there is no way to re-point it while it
// runs. Two consequences the operator used to be left to work out from a browser full of
// ERR_PROXY_CONNECTION_FAILED pages: launching with no listener at all, and editing the
// listener out from under a window that is already open.
describe('launching a browser needs a listener', () => {
  it('refuses to launch when there is no listener, and lands on the screen that adds one', async () => {
    listeners = [];
    store.listeners = [];

    const opened = await store.openPentestBrowser();

    expect(opened).toBe(false);
    expect(calls).not.toContain('launch_browser');
    // It did try to bring the proxy up first; there was simply nothing to bring up.
    expect(calls).toContain('start_listeners');
    expect(store.notice.error).toBe(true);
    expect(store.notice.text).toMatch(/No proxy listener/);
    expect(store.notice.text).toMatch(/No browser was opened/);
    expect([store.view, store.settingsSection]).toEqual(['settings', 'listener']);
  });

  it('refuses when every listener is disabled, and says how many', async () => {
    listeners = ONE.map((l) => ({ ...l, enabled: false, running: false }));
    store.listeners = listeners;

    expect(await store.openPentestBrowser()).toBe(false);
    expect(calls).not.toContain('launch_browser');
    expect(store.notice.text).toMatch(/Every proxy listener is disabled \(1 of 1\)/);
  });

  it('reports the bind failure rather than a generic message when there is one', async () => {
    listeners = ONE.map((l) => ({ ...l, running: false }));
    store.listeners = listeners;
    store.proxyError = '127.0.0.1:8080 in use';

    expect(await store.openPentestBrowser()).toBe(false);
    expect(store.notice.text).toContain('127.0.0.1:8080 in use');
  });

  it('launches at the running listener and remembers the address it used', async () => {
    listeners = ONE;
    store.listeners = ONE;

    expect(await store.openPentestBrowser()).toBe(true);

    expect(args.launch_browser.proxy).toBe('http://127.0.0.1:8080');
    expect(store.browser.opened).toBe(true);
    expect(store.browser.proxy).toEqual({ host: '127.0.0.1', port: 8080 });
    expect(store.browserStranded).toBeNull();
  });

  it('sends the browser to loopback for a wildcard listener, not to 0.0.0.0', async () => {
    listeners = [{ id: 'lan', host: '0.0.0.0', port: 8081, enabled: true, running: true }];
    store.listeners = listeners;

    await store.openPentestBrowser();

    expect(args.launch_browser.proxy).toBe('http://127.0.0.1:8081');
  });
});

describe('a listener change strands the browser already open', () => {
  // Open a browser against the single default listener, then act.
  const openBrowser = async () => {
    listeners = ONE;
    store.listeners = ONE;
    await store.openPentestBrowser();
    calls.length = 0;
    store.notice = null;
  };

  it('notices the port being changed under it, and names both addresses', async () => {
    await openBrowser();
    listeners = [{ ...ONE[0], port: 8090 }];

    await store.updateListener('default', '127.0.0.1', 8090);

    expect(store.browserStranded).toEqual({ host: '127.0.0.1', port: 8080 });
    expect(store.notice.error).toBe(true);
    expect(store.notice.text).toContain('127.0.0.1:8080');
    expect(store.notice.text).toContain('127.0.0.1:8090');
  });

  it('says nothing when the host only widens to a wildcard, which still serves loopback', async () => {
    await openBrowser();
    listeners = [{ ...ONE[0], host: '0.0.0.0' }];

    await store.updateListener('default', '0.0.0.0', 8080);

    // A warning on a change that cost the operator nothing is a warning they learn to
    // ignore, so this case has to stay quiet.
    expect(store.browserStranded).toBeNull();
    expect(store.notice).toBeNull();
  });

  it('notices the host narrowing to one LAN address', async () => {
    await openBrowser();
    listeners = [{ ...ONE[0], host: '192.168.1.10' }];

    await store.updateListener('default', '192.168.1.10', 8080);

    expect(store.browserStranded).toEqual({ host: '127.0.0.1', port: 8080 });
    expect(store.notice.text).toContain('192.168.1.10:8080');
  });

  it('notices the listener being disabled, deleted or stopped', async () => {
    for (const [what, next, act] of [
      ['disabled', [{ ...ONE[0], enabled: false, running: false }], () => store.toggleListener('default', false)],
      ['deleted', [], () => store.removeListener('default')],
      ['stopped', [{ ...ONE[0], running: false }], () => store.stopProxy()],
    ]) {
      await openBrowser();
      listeners = next;
      await act();
      expect(store.browserStranded, what).toEqual({ host: '127.0.0.1', port: 8080 });
      // With nothing left running there is no new address to move to, so the advice is
      // to start the proxy again rather than to reopen the browser.
      expect(store.notice.text, what).toMatch(/Start the proxy again/);
    }
  });

  it('says nothing when no browser is open', async () => {
    listeners = [{ ...ONE[0], port: 8090 }];
    await store.updateListener('default', '127.0.0.1', 8090);

    expect(store.browserStranded).toBeNull();
    expect(store.notice).toBeNull();
  });

  it('clears once the stranded window is reopened on the new address', async () => {
    await openBrowser();
    listeners = [{ ...ONE[0], port: 8090 }];
    await store.updateListener('default', '127.0.0.1', 8090);
    expect(store.browserStranded).not.toBeNull();

    expect(await store.openPentestBrowser()).toBe(true);

    expect(args.launch_browser.proxy).toBe('http://127.0.0.1:8090');
    expect(store.browserStranded).toBeNull();
  });
});

describe('a port the backend could not have', () => {
  // `bind_proxy` rolls forward up to 20 ports rather than let a busy port keep the app
  // down, and used to only write the substitution to the log. A listener row showing a
  // port nobody typed is half of "I changed the port and nothing works", because the
  // phone or browser configured by hand is still on the port that was asked for.
  it('says so when an added listener landed on a different port', async () => {
    listeners = [...THREE, { id: 'new', host: '127.0.0.1', port: 9091, enabled: true, running: true }];

    await store.addListener('127.0.0.1', 9090);

    expect(store.notice.error).toBe(true);
    expect(store.notice.text).toMatch(/Port 9090 is in use/);
    expect(store.notice.text).toContain('127.0.0.1:9091');
  });

  it('says so when an edited listener landed on a different port', async () => {
    listeners = [{ ...ONE[0], port: 9091 }];

    await store.updateListener('default', '127.0.0.1', 9090);

    expect(store.notice.text).toMatch(/Port 9090 is in use/);
  });

  it('stays quiet when the port asked for is the port bound', async () => {
    listeners = [{ ...ONE[0], port: 9090 }];

    await store.updateListener('default', '127.0.0.1', 9090);

    expect(store.notice).toBeNull();
  });

  it('prefers the stranded-browser warning, which already names the new address', async () => {
    // Both apply when a rebind moves the port under an open browser. The stranded one is
    // the one that must survive: it says the window is dead, and it names where the proxy
    // actually ended up.
    listeners = ONE;
    store.listeners = ONE;
    await store.openPentestBrowser();
    store.notice = null;

    listeners = [{ ...ONE[0], port: 9091 }];
    await store.updateListener('default', '127.0.0.1', 9090);

    expect(store.notice.text).toMatch(/open browser/i);
    expect(store.notice.text).toContain('127.0.0.1:9091');
  });
});
