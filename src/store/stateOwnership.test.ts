import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { useAppStore } from './useAppStore';
import type { LookupNode, StreamChunk } from '../types';

const channels = vi.hoisted(() => [] as Array<{ onmessage: (chunk: StreamChunk) => void }>);
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  Channel: class {
    onmessage = (_chunk: StreamChunk) => {};
    constructor() { channels.push(this); }
  },
}));
const node = (id: number): LookupNode => ({
  id, text: `Sentence ${id}.`, translation: `译文 ${id}`, kind: 'sentence',
  intent: 'sentence', density: 'compact', wordData: null, status: 'ready',
});
beforeEach(() => {
  useAppStore.getState().clearLookup();
  useAppStore.setState({ ...useAppStore.getInitialState(), lookupStack: [node(101)] });
  channels.length = 0;
  vi.mocked(invoke).mockReset().mockResolvedValue(undefined);
});

describe('asynchronous result ownership', () => {
  it('serializes native settings before accepting their confirmed UI values', async () => {
    let confirm!: () => void;
    vi.mocked(invoke).mockReturnValueOnce(new Promise<void>(resolve => { confirm = resolve; }));
    const first = useAppStore.getState().setHotkey('Ctrl+Shift+A');
    const second = useAppStore.getState().setHotkey('Ctrl+Shift+B');
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    confirm();
    expect(await first).toBe(true);
    expect(await second).toBe(true);
    expect(useAppStore.getState().hotkey).toBe('Ctrl+Shift+B');
  });

  it.each(['clear', 'push', 'pop'] as const)('a late back-translation cannot outlive %s navigation', async navigation => {
    if (navigation === 'pop') useAppStore.setState({ lookupStack: [node(100), node(101)] });
    const pending = useAppStore.getState().runBackTranslation();
    const old = channels[0];
    if (navigation === 'clear') useAppStore.getState().clearLookup();
    if (navigation === 'push') await useAppStore.getState().pushLookup('hello');
    if (navigation === 'pop') useAppStore.getState().popLookup();
    old.onmessage({ text: 'stale', is_done: false });
    old.onmessage({ text: '', is_done: true, error: 'late error' });
    await pending;
    expect(useAppStore.getState().backTranslation).toBeNull();
  });

  it('only the newest back-translation may complete, and its terminal event seals it', async () => {
    const old = useAppStore.getState().runBackTranslation();
    const newest = useAppStore.getState().runBackTranslation();
    channels[1].onmessage({ text: 'current', is_done: true });
    channels[0].onmessage({ text: 'old', is_done: true });
    channels[1].onmessage({ text: 'duplicate', is_done: false });
    channels[1].onmessage({ text: '', is_done: true, error: 'duplicate error' });
    await Promise.all([old, newest]);
    expect(useAppStore.getState().backTranslation).toEqual({ text: 'current', loading: false, error: null });
  });

  it('forward streams ignore both channel replays and a rejected IPC after done', async () => {
    let fail!: (reason: unknown) => void;
    vi.mocked(invoke).mockReturnValueOnce(new Promise((_accept, reject) => { fail = reject; }));
    const request = useAppStore.getState().startStreamTranslation('Sentence.', 101);
    channels[0].onmessage({ text: 'complete', is_done: true });
    channels[0].onmessage({ text: 'late', is_done: false });
    fail('late transport rejection');
    await request;
    expect(useAppStore.getState().lookupStack[0]).toMatchObject({ translation: 'complete', status: 'ready' });
    expect(useAppStore.getState().errorMessage).toBeNull();
  });
});
