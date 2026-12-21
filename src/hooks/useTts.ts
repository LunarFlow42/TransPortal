import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke, Channel } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { TtsInstallProgress, TtsInstallStatus } from '../types';

export function useTtsStatus() {
  const [status, setStatus] = useState<TtsInstallStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [mutating, setMutating] = useState(false);
  const [progress, setProgress] = useState<TtsInstallProgress | null>(null);
  const sequence = useRef(0);
  const mounted = useRef(false);
  const operation = useRef(false);

  const refresh = useCallback(async () => {
    if (!mounted.current) return;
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
    mounted.current = true;
    void refresh();
    return () => { mounted.current = false; sequence.current++; };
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
    if (!mounted.current || operation.current) return;
    operation.current = true;
    setMutating(true);
    let finished = false;
    const current = () => mounted.current && !finished;
    setActionError(null);
    setProgress({ stage: 'preparing', file: '', downloaded: 0, total: 0 });
    const channel = new Channel<TtsInstallProgress>();
    channel.onmessage = (p) => {
      if (current()) setProgress(p);
    };

    try {
      await invoke('install_onnx_tts', { onProgress: channel });
      await refresh();
    } catch (err) {
      if (current()) setActionError(String(err));
    } finally {
      finished = true;
      operation.current = false;
      if (mounted.current) { setProgress(null); setMutating(false); }
    }
  }, [refresh]);

  const deleteTts = useCallback(async () => {
    if (!mounted.current || operation.current) return;
    operation.current = true;
    setMutating(true);
    setActionError(null);
    setLoading(true);
    try {
      await invoke('delete_onnx_tts');
      await refresh();
    } catch (err) {
      if (mounted.current) setActionError(String(err));
    } finally {
      operation.current = false;
      if (mounted.current) { setLoading(false); setMutating(false); }
    }
  }, [refresh]);

  return {
    status,
    error: actionError ?? statusError,
    loading: loading || mutating,
    progress,
    refresh,
    install,
    deleteTts,
  };
}
