<script>
  // The app-wide Yes/No warning before anything destructive. Opened with
  // `await store.confirm({ title, message, yes, no })`, which resolves true only on Yes.
  // "No" starts focused, so a reflexive Enter, Escape or a click outside keeps the data.
  //
  // Optional, for a prompt that has to show WHAT the answer applies to rather than only
  // warn about it:
  //   items    [{ label, note, tag, flag }] - a row each: mono name, the line under it,
  //            a chip on the right, and `flag` to mark the row that carries the risk.
  //   kind     'consent' swaps the plain alert for the sheet layout in the styles below.
  //   eyebrow  a short kicker above the title: the stake, not the subject again.
  //   foot     a status line, in the footer bar beside the buttons.
  //
  // The sheet is a different shape because a consent prompt is not an alert. An alert
  // states one fact and wants it acknowledged; this one hands over a decision about
  // specific named code, so what is being decided about has to be the largest thing in
  // it and the buttons have to sit next to the words that say nothing has run yet.
  // Every string still comes from the store: this file carries no copy of its own.
  import { onMount } from 'svelte';
  import { store } from '../lib/store.svelte.js';

  let { dialog } = $props();
  let noBtn = $state();
  let yesBtn = $state();
  let sheet = $derived(dialog.kind === 'consent');
  // Whatever had the keyboard when the dialog opened (e.g. the History table).
  const opener = typeof document !== 'undefined' ? document.activeElement : null;

  onMount(() => {
    noBtn?.focus();
    // Hand the keyboard back on close, so arrows and Delete keep working in the table.
    return () => {
      if (opener?.isConnected) opener.focus?.();
    };
  });

  // Capture phase on the window: while the dialog is open nothing behind it reacts to a
  // key (no second delete, no Escape closing the modal underneath). Enter/Space still
  // press the focused button; Tab moves between the two buttons only.
  function onKey(e) {
    e.stopPropagation();
    if (e.key === 'Escape') {
      e.preventDefault();
      store.answerConfirm(false);
    } else if (e.key === 'Tab') {
      e.preventDefault();
      (document.activeElement === noBtn ? yesBtn : noBtn)?.focus();
    }
  }
</script>

<svelte:window onkeydowncapture={onKey} />

<div class="backdrop" role="presentation" onmousedown={(e) => e.target === e.currentTarget && store.answerConfirm(false)}>
  <div class="dialog" class:danger={dialog.danger} class:sheet role="alertdialog" aria-modal="true" aria-labelledby="confirm-title" aria-describedby="confirm-message">
    <!-- Out of the grid flow (absolute), so it spans the sheet without taking a cell. -->
    {#if sheet}<div class="band" aria-hidden="true"></div>{/if}
    <div class="icon" aria-hidden="true">
      {#if sheet}
        <!-- Code in a file, not a warning triangle: what is being allowed is a script. -->
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
          <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" />
          <path d="M14 3v5h5" />
          <path d="M10.6 12.4 9 14l1.6 1.6" />
          <path d="M13.4 12.4 15 14l-1.6 1.6" />
        </svg>
      {:else}
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <path d="M10.3 4.2 2.6 17.5a2 2 0 0 0 1.7 3h15.4a2 2 0 0 0 1.7-3L13.7 4.2a2 2 0 0 0-3.4 0z" />
          <path d="M12 9.5v4.2" />
          <path d="M12 17.2h.01" />
        </svg>
      {/if}
    </div>
    <div class="text">
      {#if dialog.eyebrow}<span class="eyebrow">{dialog.eyebrow}</span>{/if}
      <h2 id="confirm-title">{dialog.title}</h2>
      {#if dialog.message}<p id="confirm-message">{dialog.message}</p>{/if}
      <!-- Optional: the things the answer applies to, named one per row. A consent
           prompt has to show WHAT is being consented to, and a comma list inside the
           message is not readable past two items. -->
      {#if dialog.items?.length}
        <ul class="items">
          {#each dialog.items as item}
            <li class:flag={item.flag}>
              <div class="line">
                <span class="label">{item.label}</span>
                {#if item.tag}<span class="tag">{item.tag}</span>{/if}
              </div>
              {#if item.note}<span class="note">{item.note}</span>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
    <div class="bar">
      {#if dialog.foot}<p class="foot">{dialog.foot}</p>{/if}
      <div class="actions">
        <button class="btn no" bind:this={noBtn} onclick={() => store.answerConfirm(false)}>{dialog.no}</button>
        <button class="btn yes" bind:this={yesBtn} onclick={() => store.answerConfirm(true)}>{dialog.yes}</button>
      </div>
    </div>
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    /* Above modals and the snapshot editor (200). */
    z-index: 400;
    display: grid;
    place-items: center;
    padding: 24px;
    background: color-mix(in srgb, black 55%, transparent);
    animation: fade 0.12s ease-out;
  }
  .dialog {
    --tone: var(--amber);
    /* Text on a filled tone button. Amber is a light fill: white on it is unreadable. */
    --on-tone: #17120a;
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 6px 14px;
    width: min(440px, 100%);
    padding: 18px 18px 16px;
    border: 1px solid var(--border);
    border-top: 3px solid var(--tone);
    border-radius: 12px;
    background: var(--bg-elev);
    box-shadow: 0 20px 60px rgb(0 0 0 / 0.5);
    animation: pop 0.14s ease-out;
  }
  .dialog.danger {
    --tone: var(--red);
    --on-tone: #fff;
  }
  .icon {
    display: grid;
    place-items: center;
    width: 38px;
    height: 38px;
    border-radius: 50%;
    background: color-mix(in srgb, var(--tone) 16%, transparent);
    color: var(--tone);
  }
  .icon svg {
    width: 21px;
    height: 21px;
  }
  .text {
    min-width: 0;
    padding-top: 2px;
  }
  h2 {
    margin: 0;
    font: 600 14.5px/1.35 var(--sans);
    color: var(--text);
    overflow-wrap: anywhere;
  }
  p {
    margin: 6px 0 0;
    color: var(--text-dim);
    font-size: 12.5px;
    line-height: 1.5;
  }
  .items {
    margin: 8px 0 0;
    padding: 0;
    list-style: none;
    display: flex;
    flex-direction: column;
    gap: 5px;
    max-height: 160px;
    overflow: auto;
  }
  .items li {
    display: flex;
    flex-direction: column;
    gap: 1px;
    padding: 5px 8px;
    border: 1px solid var(--border);
    border-left: 2px solid var(--tone);
    border-radius: 4px;
    background: var(--bg);
    min-width: 0;
  }
  .items .label {
    font: 600 12px var(--mono);
    color: var(--text);
    overflow-wrap: anywhere;
  }
  .items .note {
    font-size: 11px;
    line-height: 1.4;
    color: var(--text-dim);
    overflow-wrap: anywhere;
  }
  /* The row that closes every dialog: the buttons, and for a sheet the status line to
     their left. A plain alert passes no `foot`, so this is the old actions row. */
  .bar {
    grid-column: 1 / -1;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: 10px 14px;
    margin-top: 12px;
  }
  .actions {
    display: flex;
    gap: 8px;
    margin-left: auto;
  }
  .btn {
    min-width: 76px;
    justify-content: center;
  }
  .btn:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .yes {
    border-color: var(--tone);
    background: var(--tone);
    color: var(--on-tone);
    font-weight: 600;
  }
  .yes:hover:not(:disabled) {
    border-color: var(--tone);
    background: color-mix(in srgb, var(--tone) 85%, #000);
  }

  /* ---------- The consent sheet (kind: 'consent') ----------
     Wider, no coloured top rule, a hazard band instead, a square glyph rather than the
     round alert badge, the named rows carrying the weight, and a footer bar that puts
     "nothing has started" next to the button that would start it. */
  .dialog.sheet {
    width: min(540px, 100%);
    padding: 18px 18px 0;
    border-top: 1px solid var(--border);
    /* The band and the footer bar run to the edges; this keeps them inside the radius. */
    overflow: hidden;
    position: relative;
  }
  .band {
    position: absolute;
    inset: 0 0 auto;
    height: 4px;
    background: repeating-linear-gradient(
      135deg,
      color-mix(in srgb, var(--tone) 90%, transparent) 0 6px,
      color-mix(in srgb, var(--tone) 26%, transparent) 6px 12px
    );
  }
  .sheet .icon {
    width: 34px;
    height: 34px;
    border-radius: 9px;
    border: 1px solid color-mix(in srgb, var(--tone) 32%, transparent);
    background: color-mix(in srgb, var(--tone) 12%, transparent);
  }
  .sheet .icon svg {
    width: 19px;
    height: 19px;
  }
  .eyebrow {
    display: block;
    margin-bottom: 4px;
    font: 600 9.5px/1 var(--mono);
    letter-spacing: 0.14em;
    text-transform: uppercase;
    color: var(--tone);
  }
  .sheet h2 {
    font-size: 15px;
  }
  .sheet .items {
    gap: 6px;
    margin-top: 11px;
    max-height: 196px;
  }
  .sheet .items li {
    gap: 3px;
    padding: 7px 9px 8px;
    /* An even frame: on a sheet the chip and the tint below say which row is the risk,
       so a toned edge on every row would be saying it of all of them. */
    border-left: 1px solid var(--border);
    border-radius: 6px;
  }
  /* The row whose code is not on this machine: red, while the sheet around it stays
     amber. The frame is a caution that is there every time; this is the thing that is
     only sometimes there, so it gets the alarming colour and keeps it meaning something. */
  .sheet .items li.flag {
    border-color: color-mix(in srgb, var(--red) 38%, var(--border));
    background: color-mix(in srgb, var(--red) 7%, var(--bg));
  }
  .line {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 10px;
    min-width: 0;
  }
  .sheet .items .label {
    font-size: 12.5px;
  }
  .tag {
    flex: none;
    padding: 2px 7px;
    border: 1px solid var(--border);
    border-radius: 999px;
    background: var(--bg-soft);
    font: 600 9.5px/1.4 var(--mono);
    letter-spacing: 0.08em;
    text-transform: uppercase;
    white-space: nowrap;
    color: var(--text-dim);
  }
  .flag .tag {
    border-color: color-mix(in srgb, var(--red) 48%, transparent);
    background: color-mix(in srgb, var(--red) 14%, transparent);
    color: var(--red);
  }
  .sheet .bar {
    margin: 16px -18px 0;
    padding: 11px 18px;
    border-top: 1px solid var(--border);
    background: var(--bg);
  }
  /* The safe answer already has the keyboard; on a sheet it should look like it does.
     :focus-visible is not enough on its own: it does not match the programmatic focus
     that follows a mouse click, which is how this dialog is almost always reached. The
     :not() keeps the two from stacking when the browser is already drawing its ring. */
  .sheet .no:focus:not(:focus-visible) {
    border-color: color-mix(in srgb, var(--accent) 55%, transparent);
    box-shadow: 0 0 0 2px var(--accent-soft);
  }
  .foot {
    flex: 1 1 200px;
    min-width: 0;
    margin: 0;
    font-size: 11px;
    line-height: 1.45;
    color: var(--text-faint);
  }

  @keyframes fade {
    from {
      opacity: 0;
    }
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: scale(0.96);
    }
  }
</style>
