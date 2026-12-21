import React from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { InteractiveSentence } from './InteractiveSentence';
import { PictureView } from './PictureView';
import { OcrPanel } from './OcrPanel';
import { OcrCardView } from './OcrCardView';
import { useAppStore } from '../store/useAppStore';
import type { MonitorUpdate, OcrEvent, OcrPicture, PictureTranslation } from '../types';

const life = vi.hoisted(() => ({
  cursor: 0,
  values: [] as unknown[],
  dependencies: [] as Array<readonly unknown[] | undefined>,
  effects: [] as Array<{ index: number; run: () => void | (() => void) }>,
  cleanups: new Map<number, () => void>(),
}));

vi.mock('react', async (original) => {
  const actual = await original<typeof import('react')>();
  const hooks = {
    useState(initial: unknown) {
      const index = life.cursor++;
      if (!(index in life.values)) {
        life.values[index] = typeof initial === 'function' ? (initial as () => unknown)() : initial;
      }
      return [
        life.values[index],
        (value: unknown) => {
          life.values[index] = typeof value === 'function' ? (value as (prev: unknown) => unknown)(life.values[index]) : value;
        },
      ];
    },
    useRef(current: unknown) {
      const index = life.cursor++;
      if (!(index in life.values)) life.values[index] = { current };
      return life.values[index];
    },
    useMemo(factory: () => unknown, dependencies: readonly unknown[]) {
      const index = life.cursor++;
      const previous = life.dependencies[index];
      if (!previous || dependencies.some((v, i) => v !== previous[i])) {
        life.dependencies[index] = dependencies;
        life.values[index] = factory();
      }
      return life.values[index];
    },
    useCallback(callback: unknown, dependencies: readonly unknown[]) {
      const index = life.cursor++;
      const previous = life.dependencies[index];
      if (!previous || dependencies.some((v, i) => v !== previous[i])) {
        life.dependencies[index] = dependencies;
        life.values[index] = callback;
      }
      return life.values[index];
    },
    useEffect(run: () => void | (() => void), dependencies?: readonly unknown[]) {
      const index = life.cursor++;
      const previous = life.dependencies[index];
      if (!dependencies || !previous || dependencies.some((v, i) => v !== previous[i])) {
        life.dependencies[index] = dependencies;
        life.effects.push({ index, run });
      }
    },
  };
  return { ...actual, ...hooks, default: { ...actual, ...hooks } };
});

vi.mock('../store/useAppStore', async (original) => {
  const actual = await original<typeof import('../store/useAppStore')>();
  const store = actual.useAppStore;
  return {
    ...actual,
    useAppStore: Object.assign(
      (selector: (s: ReturnType<typeof store.getState>) => unknown) => selector(store.getState()),
      store,
    ),
  };
});
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(), Channel: class {} }));
vi.mock('../hooks/useImageZoomPan', () => ({
  useImageZoomPan: () => ({
    isDragging: false,
    isZoomed: false,
    zoomPercent: '100%',
    containerRef: { current: null },
    resetZoom: vi.fn(),
    setScale: vi.fn(),
    onWheel: vi.fn(),
    onMouseDown: vi.fn(),
    onMouseMove: vi.fn(),
    onMouseUp: vi.fn(),
    onMouseLeave: vi.fn(),
    onDoubleClick: vi.fn(),
    transformStyle: {},
  }),
}));
vi.mock('../utils/picture', () => ({ renderPicture: vi.fn(async () => {}) }));
vi.mock('../utils/audio', () => ({ stopPronunciation: vi.fn(), isAudioPlaying: () => false, playPronunciation: vi.fn() }));
vi.mock('react-i18next', () => ({ useTranslation: () => ({ t: (key: string) => key }) }));

function resetHooks() {
  for (const cleanup of life.cleanups.values()) cleanup();
  life.cursor = 0;
  life.values.length = 0;
  life.dependencies.length = 0;
  life.effects.length = 0;
  life.cleanups.clear();
}

function renderTree<T>(fn: () => T): T {
  life.cursor = 0;
  const tree = fn();
  for (const { index, run } of life.effects.splice(0)) {
    life.cleanups.get(index)?.();
    const cleanup = run();
    if (cleanup) life.cleanups.set(index, cleanup);
    else life.cleanups.delete(index);
  }
  return tree;
}

function collectElements(node: unknown, predicate: (el: React.ReactElement<Record<string, unknown>>) => boolean): React.ReactElement<Record<string, unknown>>[] {
  const out: React.ReactElement<Record<string, unknown>>[] = [];
  const visit = (value: unknown) => {
    if (!value || typeof value !== 'object') return;
    if (Array.isArray(value)) {
      value.forEach(visit);
      return;
    }
    const el = value as React.ReactElement<Record<string, unknown>>;
    if ('type' in el && 'props' in el) {
      if (predicate(el)) out.push(el);
      visit(el.props?.children);
    }
  };
  visit(node);
  return out;
}

const samplePicture: OcrPicture = {
  width: 200,
  height: 80,
  data_url: 'data:image/png;base64,x',
  blocks: [{ id: 0, text: 'Quantum leap', x: 10, y: 10, width: 160, height: 24 }],
};

const sampleTranslation: PictureTranslation = {
  target_lang: 'en',
  blocks: [{ id: 0, text: 'Sudden breakthrough', error: null }],
};

beforeEach(() => {
  resetHooks();
  useAppStore.setState(useAppStore.getInitialState());
  vi.mocked(invoke).mockReset().mockResolvedValue({ translated_text: 'Translated English sentence' });
  vi.stubGlobal('document', { createElement: () => ({}) });
});

afterEach(() => {
  resetHooks();
  vi.unstubAllGlobals();
});

describe('clickable single words across all screenshot translation scenarios', () => {
  it('PictureView (原图翻译 & 区域自动翻译) renders both source and translated blocks as clickable InteractiveSentence by default', () => {
    // 1. With onTranslate (OcrPanel 原图翻译): defaults to clickable sentences, not textarea.
    const onTranslate = vi.fn();
    const tree = renderTree(() =>
      PictureView({ picture: samplePicture, translation: sampleTranslation, onTranslate }),
    );
    const sentences = collectElements(tree, (el) => el.type === InteractiveSentence);
    expect(sentences.map((el) => el.props.sentence)).toEqual(['Quantum leap', 'Sudden breakthrough']);
    expect(collectElements(tree, (el) => el.type === 'textarea')).toHaveLength(0);

    // 2. Clicking "校对原文" toggles edit mode to textarea without losing translated clickable words.
    const editBtn = collectElements(tree, (el) =>
      typeof el.props.onClick === 'function' && JSON.stringify(el.props.children).includes('校对原文'),
    )[0];
    expect(editBtn).toBeDefined();
    (editBtn.props.onClick as () => void)();
    const editTree = renderTree(() =>
      PictureView({ picture: samplePicture, translation: sampleTranslation, onTranslate }),
    );
    expect(collectElements(editTree, (el) => el.type === 'textarea')).toHaveLength(1);
    expect(collectElements(editTree, (el) => el.type === InteractiveSentence).map((el) => el.props.sentence)).toEqual([
      'Sudden breakthrough',
    ]);

    // 3. Without onTranslate (AutoOcrPanel 区域自动翻译): both source & translation are clickable.
    resetHooks();
    const autoTree = renderTree(() =>
      PictureView({ picture: samplePicture, translation: sampleTranslation }),
    );
    expect(collectElements(autoTree, (el) => el.type === InteractiveSentence).map((el) => el.props.sentence)).toEqual([
      'Quantum leap',
      'Sudden breakthrough',
    ]);
  });

  it('OcrPanel (打开图片 / 提取文字) renders clickable words by default and lets user switch to edit mode', () => {
    const readyEvent: OcrEvent = {
      id: 7, mode: 'text', stage: 'ready', text: 'Cognitive load theory',
      language: 'en', engine: 'onnx', elapsed_ms: 12, copied: false, copy_error: null, error: null,
    };
    const tree = renderTree(() => OcrPanel({ event: readyEvent }));
    expect(collectElements(tree, (el) => el.type === InteractiveSentence).map((el) => el.props.sentence)).toEqual([
      'Cognitive load theory',
    ]);
    expect(collectElements(tree, (el) => el.type === 'textarea')).toHaveLength(0);

    const editBtn = collectElements(tree, (el) =>
      typeof el.props.onClick === 'function' && JSON.stringify(el.props.children).includes('编辑文字'),
    )[0];
    (editBtn.props.onClick as () => void)();
    const editTree = renderTree(() => OcrPanel({ event: readyEvent }));
    expect(collectElements(editTree, (el) => el.type === 'textarea')).toHaveLength(1);
  });

  it('OcrCardView renders both original and translated text with InteractiveSentence and reuses cached translation on return', async () => {
    const cardEvent: OcrEvent = {
      id: 11, mode: 'card', stage: 'ready', text: '认知负荷',
      language: 'zh', engine: 'onnx', elapsed_ms: 15, copied: false, copy_error: null, error: null,
    };
    renderTree(() => OcrCardView({ event: cardEvent }));
    await vi.waitFor(() => {
      const tree = renderTree(() => OcrCardView({ event: cardEvent }));
      const sentences = collectElements(tree, (el) => el.type === InteractiveSentence).map((el) => el.props.sentence);
      expect(sentences).toEqual(['认知负荷', 'Translated English sentence']);
    });
    expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);

    // Simulate clicking a word (OcrCardView unmounts while LookupDeck is open) then returning via returnToCapture().
    await useAppStore.getState().pushLookup('Translated', { text: 'Translated English sentence', word: 'Translated' });
    useAppStore.getState().returnToCapture();
    resetHooks();
    const remounted = renderTree(() => OcrCardView({ event: cardEvent }));
    expect(collectElements(remounted, (el) => el.type === InteractiveSentence).map((el) => el.props.sentence)).toEqual([
      '认知负荷',
      'Translated English sentence',
    ]);
    // No redundant translate_text invocation after returning from word lookup.
    expect(vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'translate_text')).toHaveLength(1);
  });

  it('returnToCapture clears only lookupStack while preserving ocr, picture translation, and autoOcr sessions', async () => {
    const ocrEvent: OcrEvent = {
      id: 20, mode: 'picture', stage: 'ready', text: 'Quantum leap',
      language: 'en', engine: 'onnx', elapsed_ms: 10, copied: false, copy_error: null, error: null,
      picture: samplePicture,
    };
    const autoEvent: MonitorUpdate = {
      id: 3, revision: 5, active: true, selecting: false, paused: false, stage: 'watching',
      interval_ms: 2000, checks: 1, target_lang: 'zh-CN',
      region: { x: 0, y: 0, width: 200, height: 80 }, error: null,
      frame: { number: 1, picture: samplePicture, translation: sampleTranslation, engine: 'onnx', elapsed_ms: 10 },
    };
    useAppStore.setState({
      ocr: ocrEvent,
      ocrImageView: true,
      ocrPictureTranslation: sampleTranslation,
      autoOcr: autoEvent,
    });

    vi.mocked(invoke).mockResolvedValueOnce(null);
    await useAppStore.getState().pushLookup('Quantum', { text: 'Quantum leap', word: 'Quantum' });
    expect(useAppStore.getState().lookupStack).toHaveLength(1);
    expect(useAppStore.getState().lookupStack[0].text).toBe('Quantum');

    useAppStore.getState().returnToCapture();
    const state = useAppStore.getState();
    expect(state.lookupStack).toHaveLength(0);
    expect(state.ocr).toEqual(ocrEvent);
    expect(state.ocrImageView).toBe(true);
    expect(state.ocrPictureTranslation).toEqual(sampleTranslation);
    expect(state.autoOcr).toEqual(autoEvent);
  });
});