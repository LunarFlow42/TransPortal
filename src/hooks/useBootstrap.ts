import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { emit, listen } from '@tauri-apps/api/event';
import { useAppStore } from '../store/useAppStore';
import { loadSettings, saveSettings } from '../store/persistence';
import type { OcrConfig, PersistedSettings } from '../types';

/** Event used to push settings from the settings window to the overlay. */
export const SETTINGS_CHANGED_EVENT = 'transportal://settings-changed';
export const SETTINGS_SYNC_REQUEST_EVENT = 'transportal://settings-sync-request';

export interface SettingsBroadcast {
  protocol: 1;
  writer: string;
  epoch: number;
  revision: number;
  settings: Partial<PersistedSettings>;
}

const writerId = crypto.randomUUID();
let writerRevision = 0;

// These are the fields replicated into the overlay's store. Autostart and
// dictionary-source preferences have their own native/UI owners.
const replicatedKeys = [
  'provider', 'searchEngine', 'openaiConfig', 'theme', 'overlayOpacity', 'smoothTransitions',
  'hotkey', 'ocrCardHotkey', 'ocrPictureHotkey', 'ocrTextHotkey', 'ocrSearchHotkey',
  'replaceSelectionHotkey', 'silentOcrHotkey', 'inputTranslateHotkey', 'inkTranslateKey',
  'doubleCopyEnabled', 'clipboardMonitorEnabled', 'autoPronounce', 'autoCheckUpdates',
  'ocrEngine', 'ocrLanguage', 'fontSize', 'showCrosshairs', 'aiPromptTemplate', 'targetLanguage',
  'ocrPictureDefaultView', 'ttsEngine', 'ttsVoice', 'ttsSpeed',
] as const satisfies readonly (keyof PersistedSettings & keyof ReturnType<typeof useAppStore.getState>)[];

/** Ports for controlling inter-window registration, I/O and delivery in tests. */
export interface BootstrapEnvironment {
  store: typeof useAppStore;
  invoke: typeof invoke;
  listen: typeof listen;
  emit: typeof emit;
  loadSettings: typeof loadSettings;
  saveSettings: typeof saveSettings;
}

const nativeEnvironment: BootstrapEnvironment = { store: useAppStore, invoke, listen, emit, loadSettings, saveSettings };

/** Restore persisted dictionary source order/enabled flags into the Rust core. */
async function applyDictSources(
  list: PersistedSettings['dictSources'] | undefined,
  call: typeof invoke,
): Promise<void> {
  if (!list?.length) return;
  try {
    await call('set_dict_source_order', { ids: list.map((source) => source.id) });
    await Promise.all(
      list.map((source) =>
        call('set_dict_source_enabled', { id: source.id, enabled: source.enabled }),
      ),
    );
  } catch (error) {
    console.error('failed to restore dictionary sources:', error);
  }
}

/**
 * Load persisted settings on startup and keep them in sync.
 *
 * The settings window is the writer (`persist = true`): it saves changes and
 * broadcasts them. The overlay is a reader (`persist = false`): it applies
 * pushed updates so translation config stays current without a reload.
 */
export function useBootstrap(persist: boolean, environment = nativeEnvironment) {
  const ready = useRef(false);
  const [initialized, setInitialized] = useState(false);

  useEffect(() => {
    const { store, invoke, listen, emit, loadSettings, saveSettings } = environment;
    ready.current = false;
    setInitialized(false);
    let disposed = false;
    let unsubscribe: (() => void) | undefined;
    let installed = false;
    let loaded = false;
    let synchronized = false;
    let nativeRestored = !persist;
    let pushed: Partial<PersistedSettings> = {};
    let source: string | undefined;
    let receivedRevision = -1;
    let receivedEpoch = 0;
    let writerEpoch = 0;
    let publishing: Promise<void> | null = null;
    const publish = () => {
      const state = store.getState();
      const snapshot: SettingsBroadcast = {
        protocol: 1, writer: writerId, epoch: writerEpoch, revision: ++writerRevision,
        settings: structuredClone(Object.fromEntries(replicatedKeys.map(key => [key, state[key]]))),
      };
      const send = () => disposed ? Promise.resolve() : emit(SETTINGS_CHANGED_EVENT, snapshot);
      const next = publishing
        ? publishing.catch(() => {}).then(send)
        : send();
      publishing = next;
      void next.finally(() => { if (publishing === next) publishing = null; }).catch(() => {});
      return next;
    };
    const initializeReader = () => {
      if (!disposed && installed && loaded && synchronized && !ready.current) {
        ready.current = true;
        setInitialized(true);
      }
    };
    const registration = persist
      ? listen(SETTINGS_SYNC_REQUEST_EVENT, () => {
        // A request before restoration is answered by the mandatory initial
        // snapshot. A later request gets current confirmed state, even while
        // the file save is pending or has failed.
        if (!disposed && ready.current) void publish().catch(error => {
          if (!disposed) store.setState({ settingsError: `设置同步失败：${String(error)}` });
        });
      })
      : listen<SettingsBroadcast>(SETTINGS_CHANGED_EVENT, event => {
        const message = event.payload;
        if (disposed || message?.protocol !== 1 || typeof message.writer !== 'string'
          || !Number.isSafeInteger(message.epoch) || message.epoch <= 0
          || !Number.isSafeInteger(message.revision) || message.revision < 0 || !message.settings) return;
        // UUIDs only identify a writer. The shared application process orders
        // sessions, including an old session this reader has never seen.
        if (message.epoch < receivedEpoch || (message.epoch === receivedEpoch
          && (source !== message.writer || message.revision <= receivedRevision))) {
          return;
        }
        source = message.writer;
        receivedEpoch = message.epoch;
        receivedRevision = message.revision;
        pushed = structuredClone(message.settings);
        synchronized = true;
        store.getState().hydrate(pushed);
        initializeReader();
      });

    void (async () => {
      // A listen() invocation is not an installed listener until its Promise
      // resolves. Reading or requesting before this acknowledgement loses updates.
      await registration;
      installed = true;
      if (disposed) return;
      if (persist) {
        const epoch = await invoke<number>('settings_writer_epoch', { writer: writerId });
        if (disposed) return;
        if (!Number.isSafeInteger(epoch) || epoch <= 0) throw new Error('设置 writer 代次无效。');
        writerEpoch = epoch;
      } else {
        void emit(SETTINGS_SYNC_REQUEST_EVENT).catch(error => {
          if (!disposed) store.setState({ settingsError: `设置同步失败：${String(error)}` });
        });
      }
      const settings = await loadSettings().catch(error => {
        if (!disposed) store.setState({ settingsError: `设置恢复失败：${String(error)}` });
        return {} as Partial<PersistedSettings>;
      });
      if (disposed) return;
      if (!persist) {
        const native = await invoke<OcrConfig>('get_ocr_config');
        if (!disposed) store.getState().hydrate({
          ...settings, ocrEngine: native.engine, ocrLanguage: native.language ?? 'auto', ...pushed,
        });
        return;
      }

      // Only publish settings backed by a successful native registration.
      store.getState().hydrate({
        ...settings,
        hotkey: undefined,
        ocrCardHotkey: undefined,
        ocrPictureHotkey: undefined,
        ocrTextHotkey: undefined,
        ocrSearchHotkey: undefined,
        replaceSelectionHotkey: undefined,
        silentOcrHotkey: undefined,
        inputTranslateHotkey: undefined,
        inkTranslateKey: undefined,
        doubleCopyEnabled: undefined,
        clipboardMonitorEnabled: undefined,
        ocrEngine: undefined,
        ocrLanguage: undefined,
      });

      if (settings.dictSources) {
        await applyDictSources(settings.dictSources, invoke);
      }
      if (disposed) return;

      if (settings.hotkey !== undefined) {
        await store.getState().setShortcut('selection', settings.hotkey);
      }
      if (disposed) return;

      if (settings.ocrCardHotkey !== undefined) {
        await store.getState().setShortcut('ocr_card', settings.ocrCardHotkey);
      }
      if (disposed) return;

      if (settings.ocrPictureHotkey !== undefined) {
        await store.getState().setShortcut('ocr_picture', settings.ocrPictureHotkey);
      }
      if (disposed) return;

      // An empty shortcut explicitly disables the binding; only missing keys use defaults.
      const ocrSearchHotkey = settings.ocrSearchHotkey ?? settings.ocrTextHotkey;
      if (ocrSearchHotkey !== undefined) {
        await store.getState().setShortcut('ocr_search', ocrSearchHotkey);
      }
      if (disposed) return;

      if (settings.replaceSelectionHotkey !== undefined) {
        await store.getState().setShortcut('replace_selection', settings.replaceSelectionHotkey);
      }
      if (disposed) return;

      if (settings.silentOcrHotkey !== undefined) {
        await store.getState().setShortcut('silent_ocr', settings.silentOcrHotkey);
      }
      if (disposed) return;

      if (settings.inputTranslateHotkey !== undefined) {
        await store.getState().setShortcut('input_translate', settings.inputTranslateHotkey);
      }
      if (disposed) return;

      if (settings.inkTranslateKey) {
        await store.getState().setInkTranslateKey(settings.inkTranslateKey);
      }
      if (disposed) return;

      if (settings.clipboardMonitorEnabled !== undefined) {
        await store.getState().setClipboardMonitorEnabled(settings.clipboardMonitorEnabled);
      }
      if (disposed) return;

      if (settings.doubleCopyEnabled !== undefined) {
        await store.getState().setDoubleCopyEnabled(settings.doubleCopyEnabled);
      }
      if (disposed) return;

      const nativeConfig = await invoke<OcrConfig>('get_ocr_config');
      if (disposed) return;
      store.getState().hydrate({
        ocrEngine: nativeConfig.engine,
        ocrLanguage: nativeConfig.language ?? 'auto',
      });
      if (settings.ocrEngine || settings.ocrLanguage) {
        await store.getState().setOcrConfig(
          settings.ocrEngine ?? nativeConfig.engine,
          settings.ocrLanguage ?? (nativeConfig.language ?? 'auto'),
        );
      }
      if (disposed) return;
      nativeRestored = true;
    })().catch((error) => {
      if (!disposed) store.setState({ settingsError: `设置恢复失败：${String(error)}` });
    }).finally(async () => {
      if (disposed) return;
      loaded = true;
      if (!persist) { initializeReader(); return; }
      if (!installed || !nativeRestored) return;
      // Activate persistence before the initial send: edits while emit waits
      // must queue behind that snapshot instead of falling into a ready gap.
      ready.current = true;
      await publish().catch(error => {
        if (!disposed) store.setState({ settingsError: `设置同步失败：${String(error)}` });
      });
      if (disposed) return;
      setInitialized(true);
      void invoke('finish_startup_checks').catch((error) => {
        console.error('failed to finish startup checks:', error);
      });
    });

    if (persist) {
      unsubscribe = store.subscribe((state, previous) => {
        if (!ready.current) return;

        const patch: Partial<PersistedSettings> = {};
        if (state.provider !== previous.provider) patch.provider = state.provider;
        if (state.searchEngine !== previous.searchEngine) patch.searchEngine = state.searchEngine;
        if (state.openaiConfig !== previous.openaiConfig) {
          patch.openaiConfig = state.openaiConfig;
        }
        if (state.hotkey !== previous.hotkey) patch.hotkey = state.hotkey;
        if (state.ocrCardHotkey !== previous.ocrCardHotkey) patch.ocrCardHotkey = state.ocrCardHotkey;
        if (state.ocrPictureHotkey !== previous.ocrPictureHotkey) patch.ocrPictureHotkey = state.ocrPictureHotkey;
        if (state.ocrTextHotkey !== previous.ocrTextHotkey) patch.ocrTextHotkey = state.ocrTextHotkey;
        if (state.ocrSearchHotkey !== previous.ocrSearchHotkey) patch.ocrSearchHotkey = state.ocrSearchHotkey;
        if (state.replaceSelectionHotkey !== previous.replaceSelectionHotkey) patch.replaceSelectionHotkey = state.replaceSelectionHotkey;
        if (state.silentOcrHotkey !== previous.silentOcrHotkey) patch.silentOcrHotkey = state.silentOcrHotkey;
        if (state.inputTranslateHotkey !== previous.inputTranslateHotkey) patch.inputTranslateHotkey = state.inputTranslateHotkey;
        if (state.inkTranslateKey !== previous.inkTranslateKey) patch.inkTranslateKey = state.inkTranslateKey;
        if (state.doubleCopyEnabled !== previous.doubleCopyEnabled) patch.doubleCopyEnabled = state.doubleCopyEnabled;
        if (state.clipboardMonitorEnabled !== previous.clipboardMonitorEnabled) patch.clipboardMonitorEnabled = state.clipboardMonitorEnabled;
        if (state.autoPronounce !== previous.autoPronounce) patch.autoPronounce = state.autoPronounce;
        if (state.autoCheckUpdates !== previous.autoCheckUpdates) patch.autoCheckUpdates = state.autoCheckUpdates;
        if (state.ocrEngine !== previous.ocrEngine) patch.ocrEngine = state.ocrEngine;
        if (state.ocrLanguage !== previous.ocrLanguage) patch.ocrLanguage = state.ocrLanguage;
        if (state.theme !== previous.theme) patch.theme = state.theme;
        if (state.overlayOpacity !== previous.overlayOpacity) {
          patch.overlayOpacity = state.overlayOpacity;
        }
        if (state.fontSize !== previous.fontSize) patch.fontSize = state.fontSize;
        if (state.showCrosshairs !== previous.showCrosshairs) patch.showCrosshairs = state.showCrosshairs;
        if (state.aiPromptTemplate !== previous.aiPromptTemplate) patch.aiPromptTemplate = state.aiPromptTemplate;
        if (state.targetLanguage !== previous.targetLanguage) {
          patch.targetLanguage = state.targetLanguage;
        }
        if (state.ocrPictureDefaultView !== previous.ocrPictureDefaultView) {
          patch.ocrPictureDefaultView = state.ocrPictureDefaultView;
        }
        if (state.smoothTransitions !== previous.smoothTransitions) {
          patch.smoothTransitions = state.smoothTransitions;
        }
        if (state.ttsEngine !== previous.ttsEngine) patch.ttsEngine = state.ttsEngine;
        if (state.ttsVoice !== previous.ttsVoice) patch.ttsVoice = state.ttsVoice;
        if (state.ttsSpeed !== previous.ttsSpeed) patch.ttsSpeed = state.ttsSpeed;

        if (Object.keys(patch).length === 0) return;

        void saveSettings(patch).catch((error) => {
          if (!disposed) store.setState({ settingsError: `设置保存失败：${String(error)}` });
        });
        void publish().catch((error) => {
          console.error('failed to synchronize settings:', error);
        });
      });
    }

    return () => {
      disposed = true;
      unsubscribe?.();
      void registration.then(unlisten => unlisten()).catch(() => {});
    };
  }, [persist, environment]);

  return initialized;
}
