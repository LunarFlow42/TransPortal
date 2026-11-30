import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useAppStore } from '../store/useAppStore';
import type { OcrEvent, OcrStatus, ShortcutReport } from '../types';

const STATUS_RETRY_DELAYS = [500, 1000, 2000, 4000, 8000, 10_000];

function withShortcuts(status: OcrStatus, report: ShortcutReport | null): OcrStatus {
  if (!report) return status;
  const capture = report.shortcuts.find((shortcut) => shortcut.id === 'ocr_text');
  const translate = report.shortcuts.find((shortcut) => shortcut.id === 'ocr_translate');
  return { ...status,
    observing_shortcut: capture ? Boolean(capture.active) : status.observing_shortcut,
    shortcut_error: capture ? capture.error : status.shortcut_error,
    translate_shortcut_error: translate ? translate.error : status.translate_shortcut_error,
  };
}

export function useOcrEvents() {
  useEffect(() => {
    let disposed = false;
    const unlisten = listen<OcrEvent>('transportal://ocr', ({ payload }) => {
      if (!disposed) useAppStore.getState().applyOcrEvent(payload);
    });
    // Subscribe first, then replay: a screenshot completed during webview
    // startup must not disappear, or translate twice due to a duplicate event.
    void unlisten.then(async () => {
      if (disposed) return;
      const latest = await invoke<OcrEvent | null>('ocr_latest');
      if (!disposed && latest) useAppStore.getState().applyOcrEvent(latest);
    }).catch((error) => console.error('OCR event subscription failed:', error));
    return () => {
      disposed = true;
      void unlisten.then((dispose) => dispose()).catch(() => {});
    };
  }, []);
}

export function useOcrStatus() {
  const engine = useAppStore((state) => state.ocrEngine);
  const language = useAppStore((state) => state.ocrLanguage);
  const [status, setStatus] = useState<OcrStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const sequence = useRef(0);
  const mounted = useRef(false);
  const retryTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const shortcuts = useRef<ShortcutReport | null>(null);
  const refresh = useCallback(async function requestStatus(attempt = 0) {
    if (!mounted.current) return;
    if (retryTimer.current !== null) {
      clearTimeout(retryTimer.current);
      retryTimer.current = null;
    }
    const request = ++sequence.current;
    setLoading(true);
    try {
      const next = await invoke<OcrStatus>('ocr_status');
      if (mounted.current && request === sequence.current) {
        setStatus(withShortcuts(next, shortcuts.current));
        setError(null);
      }
    } catch (error) {
      if (mounted.current && request === sequence.current) {
        setError(String(error));
        // A webview can request status before the service is registered.
        // After startup retries, recover on manual refresh or an asset-change event.
        if (attempt < STATUS_RETRY_DELAYS.length) {
          retryTimer.current = setTimeout(() => {
            retryTimer.current = null;
            void requestStatus(attempt + 1);
          }, STATUS_RETRY_DELAYS[attempt]);
        }
      }
    } finally {
      if (mounted.current && request === sequence.current) setLoading(false);
    }
  }, []);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      sequence.current++;
      if (retryTimer.current !== null) clearTimeout(retryTimer.current);
      retryTimer.current = null;
    };
  }, []);
  useEffect(() => { void refresh(); }, [refresh, engine, language]);
  useEffect(() => {
    const unlisten = listen('transportal://ocr-assets-changed', () => { void refresh(); });
    return () => { void unlisten.then((dispose) => dispose()).catch(() => {}); };
  }, [refresh]);
  useEffect(() => {
    let disposed = false;
    const unlisten = listen<ShortcutReport>('transportal://shortcut-status', ({ payload }) => {
      if (disposed || payload.revision < (shortcuts.current?.revision ?? -1)) return;
      shortcuts.current = payload;
      setStatus((current) => current ? withShortcuts(current, payload) : current);
    });
    return () => {
      disposed = true;
      void unlisten.then((dispose) => dispose()).catch(() => {});
    };
  }, []);
  return { status, error, loading, refresh };
}
