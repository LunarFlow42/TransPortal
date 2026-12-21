import React from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Select, type SelectOption } from './ui';

const lifecycle = vi.hoisted(() => ({
  states: [] as unknown[], refs: [] as Array<{ current: unknown }>,
  stateIndex: 0, refIndex: 0, effects: [] as Array<() => unknown>,
}));
vi.mock('react', async importOriginal => ({
  ...await importOriginal<typeof import('react')>(),
  useId: () => 'picker-test',
  useState: (initial: unknown) => {
    const index = lifecycle.stateIndex++;
    if (index >= lifecycle.states.length) lifecycle.states.push(initial);
    return [lifecycle.states[index], (value: unknown) => {
      lifecycle.states[index] = typeof value === 'function' ? value(lifecycle.states[index]) : value;
    }];
  },
  useRef: (initial: unknown) => lifecycle.refs[lifecycle.refIndex++] ??
    (lifecycle.refs[lifecycle.refIndex - 1] = { current: initial }),
  useEffect: (effect: () => unknown) => lifecycle.effects.push(effect),
}));
vi.mock('react-i18next', () => ({ useTranslation: () => ({ t: (key: string) => key }) }));

type Element = React.ReactElement<Record<string, unknown>>;
function elements(node: React.ReactNode): Element[] {
  return React.Children.toArray(node).flatMap(child => {
    if (!React.isValidElement<Record<string, unknown>>(child)) return [];
    return [child, ...elements(child.props.children as React.ReactNode)];
  });
}
const options: SelectOption[] = [{ value: 'a', label: 'A' }, { value: 'b', label: 'B' }];
function render(props: Partial<React.ComponentProps<typeof Select>> = {}) {
  lifecycle.stateIndex = 0; lifecycle.refIndex = 0; lifecycle.effects = [];
  const node = Select({ value: 'a', onChange: vi.fn(), options, ...props }) as Element;
  lifecycle.effects.forEach(effect => effect());
  return { root: node, all: elements(node) };
}
const trigger = (view: ReturnType<typeof render>) => view.all.find(e => e.props['aria-haspopup'] === 'listbox')!;
const key = (root: Element, value: string) => {
  (root.props.onKeyDown as (event: unknown) => void)({ key: value, preventDefault: vi.fn() });
};

beforeEach(() => {
  lifecycle.states = []; lifecycle.refs = [];
  vi.stubGlobal('document', { addEventListener: vi.fn(), removeEventListener: vi.fn() });
});
afterEach(() => vi.unstubAllGlobals());

describe('Select lifecycle', () => {
  it('cannot open an empty picker or compute a modulo-zero keyboard index', () => {
    let view = render({ options: [] });
    expect(trigger(view).props.disabled).toBe(true);
    key(view.root, 'ArrowDown');
    view = render({ options: [] });
    key(view.root, 'ArrowDown');
    expect(Number.isFinite(lifecycle.states[2])).toBe(true);
    expect(trigger(view).props['aria-expanded']).toBe(false);
    expect(view.all.some(e => e.props.role === 'listbox')).toBe(false);
  });

  it('removes an already-open picker immediately when disabled or emptied', () => {
    let view = render();
    (trigger(view).props.onClick as () => void)();
    view = render();
    expect(view.all.some(e => e.props.role === 'listbox')).toBe(true);
    expect(trigger(view).props['aria-controls']).toBe('picker-test');
    view = render({ disabled: true });
    expect(view.all.some(e => e.props.role === 'listbox')).toBe(false);
    expect(trigger(view).props['aria-expanded']).toBe(false);
    view = render();
    (trigger(view).props.onClick as () => void)();
    render();
    view = render({ options: [] });
    expect(view.all.some(e => e.props.role === 'listbox')).toBe(false);
  });
});
