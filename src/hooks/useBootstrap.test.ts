import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { emit, listen } from '@tauri-apps/api/event';
import { SETTINGS_CHANGED_EVENT, SETTINGS_SYNC_REQUEST_EVENT, useBootstrap } from './useBootstrap';
import { useAppStore } from '../store/useAppStore';
import { loadSettings, saveSettings } from '../store/persistence';
import type { OcrConfig, PersistedSettings } from '../types';

const lifecycle = vi.hoisted(() => ({
  effects: [] as Array<() => (() => void) | undefined>,
  initialized: vi.fn(),
}));

// Run the effect lifecycle without a DOM; the real store, async native calls,
// persistence subscription and cancellation behavior remain under test.
vi.mock('react', async (importOriginal) => ({
  ...await importOriginal<typeof import('react')>(),
  useEffect: (effect: () => (() => void) | undefined) => lifecycle.effects.push(effect),
  useRef: (current: unknown) => ({ current }),
  useState: (initial: unknown) => [initial, lifecycle.initialized],
}));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(), Channel: class {} }));
vi.mock('@tauri-apps/api/event', () => ({ emit: vi.fn(), listen: vi.fn() }));
vi.mock('../store/persistence', () => ({ loadSettings: vi.fn(), saveSettings: vi.fn() }));

const cleanups: Array<() => void> = [];
const broadcast = (settings: Partial<PersistedSettings>) => expect.objectContaining({
  protocol: 1, settings: expect.objectContaining(settings),
});
const deferred = <T,>() => {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((accept) => { resolve = accept; });
  return { promise, resolve };
};
const mount = (persist = true) => {
  useBootstrap(persist);
  const effect = lifecycle.effects[lifecycle.effects.length - 1];
  const cleanup = effect()!;
  cleanups.push(cleanup);
  return { effect, cleanup };
};

beforeEach(() => {
  vi.clearAllMocks();
  lifecycle.effects.length = 0;
  useAppStore.setState(useAppStore.getInitialState());
  vi.mocked(loadSettings).mockReset().mockResolvedValue({});
  vi.mocked(saveSettings).mockReset().mockResolvedValue();
  vi.mocked(emit).mockReset().mockImplementation(async name => {
    if (name === SETTINGS_SYNC_REQUEST_EVENT) {
      const callback = vi.mocked(listen).mock.calls.find(([event]) => event === SETTINGS_CHANGED_EVENT)?.[1];
      callback?.({ event: SETTINGS_CHANGED_EVENT, id: 1, payload: { protocol: 1, writer: 'test-writer', epoch: 1, revision: 0, settings: {} } });
    }
  });
  vi.mocked(listen).mockReset().mockResolvedValue(() => {});
  vi.mocked(invoke).mockReset().mockImplementation(async (command, args) => {
    if (command === 'settings_writer_epoch') return 1;
    if (command === 'get_ocr_config') return { engine: 'windows', language: null };
    if (command === 'set_ocr_config') return (args as { config: OcrConfig }).config;
    return undefined;
  });
});

afterEach(() => {
  cleanups.splice(0).forEach((cleanup) => cleanup());
});

const shortcutCases = [
  ['selection', 'hotkey'],
  ['ocr_card', 'ocrCardHotkey'],
  ['ocr_picture', 'ocrPictureHotkey'],
  ['ocr_search', 'ocrSearchHotkey'],
  ['replace_selection', 'replaceSelectionHotkey'],
  ['silent_ocr', 'silentOcrHotkey'],
  ['input_translate', 'inputTranslateHotkey'],
] as const;

describe('shortcut settings startup', () => {
  it.each(shortcutCases)('keeps %s disabled after saving and restarting', async (action, key) => {
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    await useAppStore.getState().setShortcut(action, '');
    const patch = key === 'ocrSearchHotkey'
      ? { ocrSearchHotkey: '', ocrTextHotkey: '' }
      : { [key]: '' };
    expect(saveSettings).toHaveBeenCalledExactlyOnceWith(patch);

    cleanups.splice(0).forEach((cleanup) => cleanup());
    useAppStore.setState(useAppStore.getInitialState());
    vi.mocked(loadSettings).mockResolvedValue(patch);
    vi.mocked(invoke).mockClear();
    vi.mocked(saveSettings).mockClear();
    lifecycle.initialized.mockClear();
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(invoke).toHaveBeenCalledWith('set_shortcut', { action, accelerator: '' });
    expect(useAppStore.getState()[key]).toBe('');
    expect(emit).toHaveBeenLastCalledWith('transportal://settings-changed', broadcast(patch));
    expect(saveSettings).not.toHaveBeenCalled();
    const commands = vi.mocked(invoke).mock.calls.map(([command]) => command);
    expect(commands.indexOf('set_shortcut')).toBeLessThan(commands.indexOf('finish_startup_checks'));
  });

  it('retains defaults when no shortcuts have been saved', async () => {
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(invoke).not.toHaveBeenCalledWith('set_shortcut', expect.anything());
    for (const [, key] of shortcutCases) {
      expect(useAppStore.getState()[key]).toBe(useAppStore.getInitialState()[key]);
    }
  });

  it.each(['', 'Ctrl+Shift+Y'])('restores the legacy OCR shortcut %j', async (accelerator) => {
    vi.mocked(loadSettings).mockResolvedValue({ ocrTextHotkey: accelerator });
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(invoke).toHaveBeenCalledWith('set_shortcut', { action: 'ocr_search', accelerator });
    expect(useAppStore.getState().ocrTextHotkey).toBe(accelerator);
    expect(useAppStore.getState().ocrSearchHotkey).toBe(accelerator);
  });

  it('honors an explicitly disabled OCR search shortcut over the legacy binding', async () => {
    vi.mocked(loadSettings).mockResolvedValue({ ocrSearchHotkey: '', ocrTextHotkey: 'Alt+Shift+C' });
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(invoke).toHaveBeenCalledWith('set_shortcut', { action: 'ocr_search', accelerator: '' });
    expect(useAppStore.getState().ocrSearchHotkey).toBe('');
    expect(useAppStore.getState().ocrTextHotkey).toBe('');
  });

  it.each(shortcutCases)('restores a custom %s binding', async (action, key) => {
    vi.mocked(loadSettings).mockResolvedValue({ [key]: 'Ctrl+Shift+Y' });
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(invoke).toHaveBeenCalledWith('set_shortcut', { action, accelerator: 'Ctrl+Shift+Y' });
    expect(useAppStore.getState()[key]).toBe('Ctrl+Shift+Y');
  });
});

describe('automatic update preference startup', () => {
  it('defaults to enabled for a settings file without the new key', async () => {
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(useAppStore.getState().autoCheckUpdates).toBe(true);
    expect(emit).toHaveBeenCalledWith('transportal://settings-changed', broadcast({ autoCheckUpdates: true }));
    expect(saveSettings).not.toHaveBeenCalled();
  });

  it('persists disabling checks, restores it after restart and saves re-enabling', async () => {
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    useAppStore.getState().setAutoCheckUpdates(false);
    expect(saveSettings).toHaveBeenCalledExactlyOnceWith({ autoCheckUpdates: false });
    expect(emit).toHaveBeenLastCalledWith('transportal://settings-changed', broadcast({ autoCheckUpdates: false }));

    cleanups.splice(0).forEach((cleanup) => cleanup());
    useAppStore.setState(useAppStore.getInitialState());
    vi.mocked(loadSettings).mockResolvedValue({ autoCheckUpdates: false });
    vi.mocked(saveSettings).mockClear();
    lifecycle.initialized.mockClear();
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(useAppStore.getState().autoCheckUpdates).toBe(false);
    expect(emit).toHaveBeenLastCalledWith('transportal://settings-changed', broadcast({ autoCheckUpdates: false }));
    expect(saveSettings).not.toHaveBeenCalled();

    useAppStore.getState().setAutoCheckUpdates(true);
    expect(saveSettings).toHaveBeenCalledExactlyOnceWith({ autoCheckUpdates: true });
  });
});

describe('settings pipeline field coverage', () => {
  it('persists and broadcasts search-engine resets through the same writer', async () => {
    vi.mocked(loadSettings).mockResolvedValue({ searchEngine: 'google' });
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(emit).toHaveBeenCalledWith('transportal://settings-changed', broadcast({ searchEngine: 'google' }));
    await useAppStore.getState().resetToDefaults();
    await vi.waitFor(() => expect(saveSettings).toHaveBeenCalledWith(expect.objectContaining({ searchEngine: 'auto' })));
    await vi.waitFor(() => expect(emit).toHaveBeenCalledWith('transportal://settings-changed', broadcast({ searchEngine: 'auto' })));
  });

  it('snapshots a nested queued broadcast before later mutations', async () => {
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    const blocked = deferred<void>();
    vi.mocked(emit).mockReturnValueOnce(blocked.promise);
    useAppStore.getState().setTheme('dark');
    useAppStore.getState().setOpenaiConfig({ model: 'snapshot-model' });
    useAppStore.getState().openaiConfig.model = 'later-mutation';
    blocked.resolve();
    await vi.waitFor(() => expect(emit).toHaveBeenLastCalledWith('transportal://settings-changed', broadcast({
      openaiConfig: expect.objectContaining({ model: 'snapshot-model' }),
    })));
  });
});

describe('OCR settings startup', () => {
  it('recovers a broadcast missed before listener installation while disk is still stale', async () => {
    const registration = deferred<() => void>();
    let installed = false;
    let receive: ((event: { event: string; id: number; payload: unknown }) => void) | undefined;
    vi.mocked(loadSettings).mockResolvedValue({ targetLanguage: 'zh-CN' });
    vi.mocked(listen).mockImplementation((_name, callback) => {
      receive = callback as typeof receive;
      return registration.promise.then(unlisten => { installed = true; return unlisten; });
    });
    vi.mocked(emit).mockImplementation(async (name) => {
      // A writer has already confirmed/broadcast English, but its file save is
      // delayed. Its current snapshot is available once a reader asks for it.
      if (name === 'transportal://settings-sync-request' && installed) receive?.({
        event: 'transportal://settings-changed', id: 1,
        payload: { protocol: 1, writer: 'test-writer', epoch: 1, revision: 2, settings: { targetLanguage: 'en' } },
      });
    });
    mount(false);
    await emit('transportal://settings-changed', { targetLanguage: 'en' }); // Dropped before registration.
    registration.resolve(() => {});
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(useAppStore.getState().targetLanguage).toBe('en');
    expect(saveSettings).not.toHaveBeenCalled();
  });

  it('reader bootstrap cannot roll back a live update or re-register native settings', async () => {
    const disk = deferred<Partial<PersistedSettings>>();
    vi.mocked(loadSettings).mockReturnValueOnce(disk.promise);
    mount(false);
    const callback = vi.mocked(listen).mock.calls[0][1];
    callback({ event: 'transportal://settings-changed', id: 1, payload: { protocol: 1, writer: 'test-writer', epoch: 1, revision: 2,
      settings: { hotkey: '', theme: 'light', ocrEngine: 'onnx' } } });
    disk.resolve({ hotkey: 'Alt+Q', theme: 'dark', ocrEngine: 'windows' });
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(useAppStore.getState()).toMatchObject({ hotkey: '', theme: 'light', ocrEngine: 'onnx' });
    expect(invoke).toHaveBeenCalledExactlyOnceWith('get_ocr_config');
    expect(saveSettings).not.toHaveBeenCalled();
  });

  it('waits for native restoration before enabling edits, then saves subsequent engine changes', async () => {
    const restore = deferred<OcrConfig>();
    vi.mocked(loadSettings).mockResolvedValue({ ocrEngine: 'onnx', ocrLanguage: 'auto' });
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'settings_writer_epoch') return 1;
      if (command === 'get_ocr_config') return { engine: 'windows', language: null };
      if (command === 'set_ocr_config') {
        const config = (args as { config: OcrConfig }).config;
        return config.engine === 'onnx' ? restore.promise : config;
      }
      return undefined;
    });
    mount();
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('set_ocr_config', {
      config: { engine: 'onnx', language: null },
    }));
    expect(lifecycle.initialized).not.toHaveBeenCalledWith(true);
    expect(invoke).not.toHaveBeenCalledWith('finish_startup_checks');
    expect(saveSettings).not.toHaveBeenCalled();

    restore.resolve({ engine: 'onnx', language: null });
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(invoke).toHaveBeenCalledWith('finish_startup_checks');
    expect(emit).toHaveBeenCalledWith('transportal://settings-changed', broadcast({
      provider: 'bing_free',
      searchEngine: 'auto',
      openaiConfig: {
        api_key: '',
        base_url: 'https://api.openai.com/v1',
        model: 'gpt-4o-mini',
        temperature: 0.3,
      },
      theme: 'system',
      overlayOpacity: 0.72,
      smoothTransitions: true,
      hotkey: 'Alt+Q',
      ocrCardHotkey: 'Alt+Shift+X',
      ocrPictureHotkey: 'Alt+S',
      ocrTextHotkey: 'Alt+Shift+C',
      ocrSearchHotkey: 'Alt+Shift+C',
      replaceSelectionHotkey: 'Alt+Z',
      silentOcrHotkey: 'Alt+Shift+S',
      inputTranslateHotkey: 'Alt+Space',
      inkTranslateKey: 'None',
      doubleCopyEnabled: true,
      clipboardMonitorEnabled: false,
      autoPronounce: true,
      autoCheckUpdates: true,
      ocrEngine: 'onnx',
      ocrLanguage: 'auto',
      fontSize: 14,
      showCrosshairs: true,
      aiPromptTemplate: 'direct',
      targetLanguage: 'zh-CN',
      ocrPictureDefaultView: 'translated',
      ttsEngine: 'kokoro_onnx',
      ttsVoice: 'af_heart',
      ttsSpeed: 1.0,
    }));
    expect(saveSettings).not.toHaveBeenCalled();
    await useAppStore.getState().setOcrEngine('windows');
    expect(saveSettings).toHaveBeenCalledExactlyOnceWith({ ocrEngine: 'windows' });
  });

  it('a disposed startup cannot unlock the persistence writer for its replacement', async () => {
    const first = deferred<Partial<PersistedSettings>>();
    const second = deferred<Partial<PersistedSettings>>();
    vi.mocked(loadSettings).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    const { effect, cleanup } = mount();
    await vi.waitFor(() => expect(loadSettings).toHaveBeenCalledTimes(1));
    cleanup();
    cleanups.push(effect()!);
    first.resolve({ ocrEngine: 'onnx' });
    await first.promise;
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(lifecycle.initialized).not.toHaveBeenCalledWith(true);
    expect(invoke).not.toHaveBeenCalledWith('finish_startup_checks');
    expect(invoke).not.toHaveBeenCalledWith('set_ocr_config', expect.anything());

    second.resolve({});
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(lifecycle.initialized.mock.calls.filter(([ready]) => ready)).toHaveLength(1);
  });

  it('reports startup and save failures while allowing a later engine change', async () => {
    vi.mocked(loadSettings).mockRejectedValueOnce(new Error('settings unavailable'));
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(useAppStore.getState().settingsError).toContain('settings unavailable');

    vi.mocked(saveSettings).mockRejectedValueOnce(new Error('disk unavailable'));
    await useAppStore.getState().setOcrEngine('onnx');
    await vi.waitFor(() => expect(useAppStore.getState().settingsError).toContain('disk unavailable'));
    expect(useAppStore.getState().ocrEngine).toBe('onnx');
  });

  it('does not publish an unconfirmed default engine when native restoration fails', async () => {
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'settings_writer_epoch') return 1;
      throw new Error('native configuration unavailable');
    });
    mount();
    await vi.waitFor(() => expect(useAppStore.getState().settingsError).toContain('native configuration unavailable'));
    expect(lifecycle.initialized).not.toHaveBeenCalledWith(true);
    expect(emit).not.toHaveBeenCalledWith(SETTINGS_CHANGED_EVENT, expect.anything());
  });

  it('restores a disabled double-copy shortcut before startup checks and saves re-enabling it', async () => {
    vi.mocked(loadSettings).mockResolvedValue({ doubleCopyEnabled: false });
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(invoke).toHaveBeenCalledWith('set_double_copy_enabled', { enabled: false });
    const commands = vi.mocked(invoke).mock.calls.map(([command]) => command);
    expect(commands.indexOf('set_double_copy_enabled')).toBeLessThan(commands.indexOf('finish_startup_checks'));
    expect(useAppStore.getState().doubleCopyEnabled).toBe(false);
    expect(saveSettings).not.toHaveBeenCalled();
    await useAppStore.getState().setDoubleCopyEnabled(true);
    expect(saveSettings).toHaveBeenCalledExactlyOnceWith({ doubleCopyEnabled: true });
  });

  it('restores targetLanguage setting and saves changing it in persist mode', async () => {
    vi.mocked(loadSettings).mockResolvedValue({ targetLanguage: 'ja' });
    mount();
    await vi.waitFor(() => expect(lifecycle.initialized).toHaveBeenCalledWith(true));
    expect(useAppStore.getState().targetLanguage).toBe('ja');
    expect(saveSettings).not.toHaveBeenCalled();
    useAppStore.getState().setTargetLanguage('en');
    expect(saveSettings).toHaveBeenCalledWith({ targetLanguage: 'en' });
  });
});
