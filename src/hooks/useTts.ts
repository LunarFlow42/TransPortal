import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke, Channel } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { TtsInstallProgress, TtsInstallStatus } from '../types';

export function useTtsStatus() {
  const [status, setStatus] = useState<TtsInstallStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [progress, setProgress] = useState<TtsInstallProgress | null>(null);
  const sequence = useRef(0);

  const refresh = useCallback(async () => {
    const request = ++sequence.current;
    setLoading(true);
    try {
      const next = await invoke<TtsInstallStatus>('tts_status');
      if (request === sequence.current) {
        setStatus(next);
        setStatusError(null);
      }
    } catch (err) {
      if (request === sequence.current) setStatusError(String(err));
    } finally {
      if (request === sequence.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    const unlisten = listen('transportal://tts-assets-changed', () => {
      void refresh();
    });
    return () => {
      void unlisten.then((dispose) => dispose()).catch(() => {});
    };
  }, [refresh]);

  const install = useCallback(async () => {
    setActionError(null);
    setProgress({ stage: 'preparing', file: '', downloaded: 0, total: 0 });
    const channel = new Channel<TtsInstallProgress>();
    channel.onmessage = (p) => {
      setProgress(p);
    };

    try {
      await invoke('install_onnx_tts', { onProgress: channel });
      await refresh();
    } catch (err) {
      setActionError(String(err));
    } finally {
      setProgress(null);
    }
  }, [refresh]);

  const deleteTts = useCallback(async () => {
    setActionError(null);
    setLoading(true);
    try {
      await invoke('delete_onnx_tts');
      await refresh();
    } catch (err) {
      setActionError(String(err));
      setLoading(false);
    }
  }, [refresh]);

  return {
    status,
    error: actionError ?? statusError,
    loading,
    progress,
    refresh,
    install,
    deleteTts,
  };
}
