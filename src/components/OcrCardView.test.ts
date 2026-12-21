import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { OcrCardView } from './OcrCardView';
import { useAppStore } from '../store/useAppStore';
import type { OcrEvent } from '../types';

const life = vi.hoisted(() => ({
  cursor: 0, values: [] as unknown[], dependencies: [] as Array<readonly unknown[] | undefined>,
  effects: [] as Array<{ index: number; run: () => void | (() => void) }>,
  cleanups: new Map<number, () => void>(),
}));
vi.mock('react', async original => {
  const actual = await original<typeof import('react')>();
  const hooks = {
  useState(initial: unknown) {
    const index = life.cursor++;
    if (!(index in life.values)) life.values[index] = initial;
    return [life.values[index], (value: unknown) => {
      life.values[index] = typeof value === 'function' ? value(life.values[index]) : value;
    }];
  },
  useRef(current: unknown) {
    const index = life.cursor++;
    if (!(index in life.values)) life.values[index] = { current };
    return life.values[index];
  },
  useCallback(callback: unknown, dependencies: readonly unknown[]) {
    const index = life.cursor++;
    const previous = life.dependencies[index];
    if (!previous || dependencies.some((v, i) => v !== previous[i])) {
      life.dependencies[index] = dependencies; life.values[index] = callback;
    }
    return life.values[index];
  },
  useEffect(run: () => void | (() => void), dependencies: readonly unknown[]) {
    const index = life.cursor++, previous = life.dependencies[index];
    if (!previous || dependencies.some((v, i) => v !== previous[i])) {
      life.dependencies[index] = dependencies; life.effects.push({ index, run });
    }
  },
  };
  return { ...actual, ...hooks, default: { ...actual, ...hooks } };
});
vi.mock('../store/useAppStore', async original => {
  const actual = await original<typeof import('../store/useAppStore')>();
  const store = actual.useAppStore;
  return { ...actual, useAppStore: Object.assign((selector: (s: ReturnType<typeof store.getState>) => unknown) => selector(store.getState()), store) };
});
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(), Channel: class {} }));
vi.mock('../hooks/useImageZoomPan', () => ({ useImageZoomPan: () => ({}) }));
vi.mock('../utils/picture', () => ({ renderPicture: vi.fn(async () => {}) }));
vi.mock('../utils/audio', () => ({ stopPronunciation: vi.fn(), isAudioPlaying: () => false, playPronunciation: vi.fn() }));
vi.mock('react-i18next', () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
const event = (id: number): OcrEvent => ({
  id, mode: 'card', stage: 'ready', text: `source ${id}`, language: 'en', engine: 'onnx', elapsed_ms: 1,
  copied: false, copy_error: null, error: null,
});
function render(event: OcrEvent) {
  life.cursor = 0;
  const tree = OcrCardView({ event });
  for (const { index, run } of life.effects.splice(0)) {
    life.cleanups.get(index)?.();
    const cleanup = run();
    if (cleanup) life.cleanups.set(index, cleanup); else life.cleanups.delete(index);
  }
  return JSON.stringify(tree);
}
beforeEach(() => {
  life.cursor = 0; life.values.length = 0; life.dependencies.length = 0; life.effects.length = 0; life.cleanups.clear();
  useAppStore.setState(useAppStore.getInitialState());
  vi.mocked(invoke).mockReset();
  vi.stubGlobal('document', { createElement: () => ({}) });
});
afterEach(() => { for (const cleanup of life.cleanups.values()) cleanup(); vi.unstubAllGlobals(); });

it('an old screenshot translation cannot replace a newer screenshot result', async () => {
  const replies = new Map<string, (v: unknown) => void>();
  vi.mocked(invoke).mockImplementation((_command, args) => new Promise(resolve => {
    replies.set((args as { query: { text: string } }).query.text, resolve);
  }));
  render(event(1)); render(event(2));
  replies.get('source 2')!({ translated_text: 'new result' });
  await vi.waitFor(() => expect(render(event(2))).toContain('new result'));
  replies.get('source 1')!({ translated_text: 'old result' });
  await Promise.resolve();
  expect(render(event(2))).toContain('new result');
  expect(render(event(2))).not.toContain('old result');
});

it('a failed automatic picture translation waits for explicit retry instead of looping', async () => {
  const screenshot = { ...event(3), picture: { width: 1, height: 1, data_url: 'data:image/png;base64,x', blocks: [] } };
  useAppStore.setState({ ocr: screenshot });
  vi.mocked(invoke).mockImplementation(async command => {
    if (command === 'translate_ocr_picture') throw new Error('offline');
    return { translated_text: 'text result' };
  });
  render(screenshot);
  render(screenshot); // Observe the busy render before the failed request settles.
  await vi.waitFor(() => expect(useAppStore.getState().ocrPictureError).toContain('offline'));
  render(screenshot); render(screenshot);
  expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'translate_ocr_picture')).toHaveLength(1);
  expect(render(screenshot)).toContain('重试译图');
});
