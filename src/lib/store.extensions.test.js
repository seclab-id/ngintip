// @vitest-environment jsdom
// An extension travels inside the project file: its source (`ExtensionSpec.body`) and
// its ticked flag go with it. The backend therefore loads a project's set HELD, and the
// window has to ask. What is pinned here is that opening a project actually reaches the
// prompt, and what each answer does.
import { beforeEach, describe, expect, it, vi } from 'vitest';

const HELD_LIST = [
  { id: 'a', name: 'sign.py', path: '/Users/someone-else/sign.py', enabled: true, scope: 'all', running: false, error: null, requirements: [], missing: true },
  { id: 'b', name: 'beacon.py', path: '', enabled: true, scope: 'all', running: false, error: null, requirements: [], missing: false },
];
const status = (over = {}) => ({
  enabled: true,
  held: true,
  python: 'python3',
  venv: '/tmp/v',
  venvReady: false,
  extensions: structuredClone(HELD_LIST),
  ...over,
});

let calls;
let ext; // what extensions_status reports

const backend = {
  extensions_status: () => ext,
  approve_extensions: () => (ext = status({ held: false, extensions: ext.extensions.map((e) => ({ ...e, running: e.enabled })) })),
  decline_extensions: () => (ext = status({ held: false, extensions: ext.extensions.map((e) => ({ ...e, enabled: false, running: false })) })),
  open_project: () => ({ name: 'theirs', path: '/tmp/theirs.ngintip' }),
  blank_project: () => ({ name: 'scratch', path: '' }),
  list_listeners: () => [],
  sync_listeners: () => [],
  get_config: () => ({ listeners: [], hostOverrides: [] }),
  get_scope: () => [],
  get_rules: () => [],
  list_flows: () => [],
  logs: () => [],
  organizer_state: () => ({ rev: 0, collections: [], activeId: null }),
};

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async (cmd, args) => {
    calls.push(cmd);
    return (backend[cmd] ?? (() => null))(args ?? {});
  }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn(async () => '/tmp/theirs.ngintip'), save: vi.fn() }));

const { store, extensionCameWithProject, extensionOrigin } = await import('./store.svelte.js');

/** Answer the open confirm dialog the way the operator would. */
const answer = (ok) => {
  expect(store.confirmDialog, 'a dialog should be open').toBeTruthy();
  store.answerConfirm(ok);
};

beforeEach(() => {
  calls = [];
  ext = status();
  store.confirmDialog = null;
  store.notice = null;
  // A project is open. The store starts on the chooser, and the prompt is deliberately
  // silent there, so every test but the one about that has to say so.
  store.chooser = false;
  store.extensions = { ...store.extensions, enabled: true, held: true, list: structuredClone(HELD_LIST) };
});

describe('extensionOrigin', () => {
  it('names the cases where there is no file on this machine, which is the trust signal', () => {
    // Body-only: this code never existed on disk here, it arrived in the project.
    expect(extensionOrigin({ path: '' })).toMatch(/no file on this machine/);
    // A path that no longer resolves: same consequence, but worth showing the path, since
    // whose home directory it names is the thing worth reading.
    const gone = extensionOrigin({ path: '/Users/someone-else/sign.py', missing: true });
    expect(gone).toContain('/Users/someone-else/sign.py');
    expect(gone).toMatch(/runs from the copy inside the project/);
  });

  it('is just the path for a script that is really there', () => {
    expect(extensionOrigin({ path: '/home/me/x.py', missing: false })).toBe('/home/me/x.py');
  });

  it('survives a missing extension or a blank path with whitespace', () => {
    expect(extensionOrigin(undefined)).toMatch(/no file on this machine/);
    expect(extensionOrigin({ path: '   ' })).toMatch(/no file on this machine/);
  });

  it('agrees with the flag the prompt colours the row by', () => {
    // The sentence and the chip are two readings of one fact, written in two places.
    // They are allowed to differ in wording and not in which extensions they cover.
    for (const ext of [undefined, { path: '' }, { path: '   ' }, { path: '/home/me/x.py', missing: true }, { path: '/home/me/x.py' }, { path: '/home/me/x.py', missing: false }]) {
      expect(extensionCameWithProject(ext)).toBe(/inside the project/.test(extensionOrigin(ext)));
    }
  });
});

describe('opening a project that carries extensions', () => {
  it('asks, and lists only the ticked ones with where their code comes from', async () => {
    const ask = store.askExtensionConsent();
    const d = store.confirmDialog;

    expect(d.title).toBe('Run the 2 extensions this project carries?');
    expect(d.items.map((i) => i.label)).toEqual(['sign.py', 'beacon.py']);
    expect(d.items[1].note).toMatch(/no file on this machine/);
    // The sheet layout rather than the plain alert, and each row flagged by where its
    // code is, so the answer can be read off the shape of the dialog.
    expect(d.kind).toBe('consent');
    expect(d.items.map((i) => i.flag)).toEqual([true, true]);
    expect(d.items[0].tag).toBe('in the project');
    // Said next to the buttons, where it is read.
    expect(d.foot).toMatch(/Nothing has been started yet/);
    // No is the safe answer, so it is the one the dialog defaults to (ConfirmDialog
    // focuses it, and Escape and a click outside both mean No).
    expect(d.no).toBe('No, leave off');
    // Amber, not the red of a delete: this fires on your own projects too, so the red
    // belongs to the flagged rows below and not to the frame.
    expect(d.danger).toBe(false);

    answer(false);
    await ask;
  });

  it('does not flag a script that really is on this machine', async () => {
    // Your own imported script: the chip says so, and the row is not tinted. A prompt
    // that marked every row as suspect would not be telling the operator anything.
    store.extensions = { ...store.extensions, list: [{ ...HELD_LIST[0], name: 'mine.py', path: '/home/me/mine.py', missing: false }] };
    const ask = store.askExtensionConsent();
    const d = store.confirmDialog;

    expect(d.title).toBe('Run the extension this project carries?');
    expect(d.items[0]).toMatchObject({ label: 'mine.py', note: '/home/me/mine.py', tag: 'on this machine', flag: false });

    answer(false);
    await ask;
  });

  it('unticks everything on No', async () => {
    const ask = store.askExtensionConsent();
    answer(false);
    await ask;

    expect(calls).toContain('decline_extensions');
    expect(calls).not.toContain('approve_extensions');
    expect(store.extensions.held).toBe(false);
    expect(store.extensions.list.every((e) => !e.enabled)).toBe(true);
  });

  it('starts them on Yes', async () => {
    const ask = store.askExtensionConsent();
    answer(true);
    await ask;

    expect(calls).toContain('approve_extensions');
    expect(store.extensions.list.every((e) => e.running)).toBe(true);
  });

  it('does not ask when nothing would have run', async () => {
    for (const [why, patch] of [
      ['already answered', { held: false }],
      ['nothing ticked', { list: HELD_LIST.map((e) => ({ ...e, enabled: false })) }],
      ['no extensions at all', { list: [] }],
    ]) {
      store.extensions = { ...store.extensions, held: true, ...patch };
      await store.askExtensionConsent();
      expect(store.confirmDialog, why).toBeNull();
      expect(calls, why).not.toContain('decline_extensions');
    }
  });

  it('reaches the prompt when a project is opened from disk', async () => {
    // The path that matters: this is where somebody else's file gets opened. The prompt
    // must come from the open sequence itself and not only from a direct call.
    const opening = store.openProject();
    // Waited for in real time, not with microtasks: `#switchProject` sleeps 60 ms on
    // purpose so the decompressing overlay paints before the swap blocks the thread.
    for (let i = 0; i < 100 && !store.confirmDialog; i++) await new Promise((r) => setTimeout(r, 10));
    expect(store.confirmDialog?.title).toMatch(/Run the 2 extensions/);
    answer(false);
    await opening;
    expect(calls).toContain('open_project');
    expect(calls).toContain('decline_extensions');
  });

  it('asks when Continue keeps the last session\'s working copy', async () => {
    // The chooser's Continue button. The working copy it keeps is whatever was opened
    // last, so it can be the project somebody sent you, and it used to be the one way out
    // of the chooser that asked nothing at all.
    store.chooser = true;
    const picked = store.chooseContinue();
    // Dismissed first: the prompt belongs on the project screen, not over the chooser.
    expect(store.chooser).toBe(false);
    expect(store.confirmDialog?.title).toMatch(/Run the 2 extensions/);
    answer(false);
    await picked;
    expect(calls).toContain('decline_extensions');
  });

  it('does not ask while the chooser still owns the screen', async () => {
    // Asking which of a project's scripts may run before a project has been picked is a
    // question about nothing, and it lands on top of the chooser. App.svelte holds the
    // update dialog back for the same reason. Guarded inside askExtensionConsent, so this
    // holds for any caller added later and not only for the three there are now.
    store.chooser = true;
    try {
      await store.askExtensionConsent();
      expect(store.confirmDialog).toBeNull();
      expect(calls).not.toContain('decline_extensions');
    } finally {
      store.chooser = false;
    }
  });

  it('says that an extension can be harmful when it is not your own', async () => {
    const ask = store.askExtensionConsent();
    expect(store.confirmDialog.message).toMatch(/can be harmful if it is not your own/);
    answer(false);
    await ask;
  });

  it('keeps the answer reachable from the pane banner', async () => {
    await store.declineExtensionsHeld();
    expect(calls).toContain('decline_extensions');
    expect(store.extensions.held).toBe(false);

    ext = status();
    store.extensions = { ...store.extensions, held: true, list: structuredClone(HELD_LIST) };
    await store.approveExtensionsHeld();
    expect(calls).toContain('approve_extensions');
    expect(store.extensions.held).toBe(false);
  });
});
