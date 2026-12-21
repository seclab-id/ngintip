// The Performance hints have to stay reachable without a mouse.
//
// They were reachable through a `tabindex` on the hint itself, which Svelte rightly
// warns about: a span is not interactive, so that was a focus stop where Enter does
// nothing and a screen reader reads the label rather than the hint, since the hint text
// lives in a `data-hint` attribute. The affordance moved to the field it describes.
//
// Asserted as source, because the thing under test is a `::after` revealed by
// `:focus-within`, and jsdom reports neither. svelte-check cannot stand in for this
// either: deleting the rule that reveals the hint produces no warning at all, it just
// quietly takes the explanation away from anyone not using a pointer.
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const file = readFileSync(resolve(import.meta.dirname, 'SettingsView.svelte'), 'utf8');
const css = file.slice(file.lastIndexOf('<style>'));

describe('Settings hints', () => {
  it('has hints to explain the Performance fields', () => {
    // If these ever move or go away, the two tests below would pass by vacuum.
    expect(file.match(/<span class="hint" data-hint=/g)?.length ?? 0).toBeGreaterThanOrEqual(4);
  });

  it('does not make a focus stop out of an element that does nothing when focused', () => {
    expect(file).not.toMatch(/<span class="hint"[^>]*tabindex/);
  });

  it('shows a hint when its field takes focus, so tabbing to the field explains it', () => {
    const at = css.indexOf('.form label:focus-within .hint::after');
    expect(at, 'no rule reveals a hint on focus').toBeGreaterThan(-1);
    // It has to share the block that makes the tooltip visible, not merely exist.
    const block = css.slice(at, css.indexOf('}', at));
    expect(block).toMatch(/visibility:\s*visible/);
  });
});
