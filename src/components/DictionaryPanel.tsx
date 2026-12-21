import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Channel, invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { BookOpen, ChevronDown, ChevronUp, Download, Loader2, Upload } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Button, HoverTipText, IconButton, Pill, Switch } from './ui';
import { cn } from '../utils/cn';
import { saveSettings } from '../store/persistence';
import { holdAutoHide } from '../utils/autoHide';
import type { DictProgress, DictSourceInfo, DictStatus } from '../types';

/** Format large entry counts in a locale-friendly way. */
function formatCount(count: number, isZh: boolean): string {
  if (isZh) {
    if (count >= 10000) return `${(count / 10000).toFixed(2)} 万`;
    if (count >= 1000) return `${(count / 1000).toFixed(1)} 千`;
    return count.toLocaleString();
  }
  if (count >= 1000000) return `${(count / 1000000).toFixed(2)}M`;
  if (count >= 1000) return `${(count / 1000).toFixed(1)}k`;
  return count.toLocaleString();
}

/**
 * Dictionary source configuration.
 *
 * Every lookup source is an ordered, toggleable option. Online sources are
 * enabled by default; the local ECCEDICT store is optional and only available
 * once a dictionary has been imported.
 */
export const DictionaryPanel: React.FC = () => {
  const { t, i18n } = useTranslation();
  const isZh = i18n.language.startsWith('zh');
  const [status, setStatus] = useState<DictStatus | null>(null);
  const [sources, setSources] = useState<DictSourceInfo[]>([]);
  const [busy, setBusy] = useState<'import' | 'download' | 'sources' | null>(null);
  const operation = useRef(false);
  const mounted = useRef(false);
  const refreshSequence = useRef(0);
  const [message, setMessage] = useState<string | null>(null);
  const [progress, setProgress] = useState<{
    downloaded: number;
    total: number | null;
  } | null>(null);

  const refresh = useCallback(async () => {
    const request = ++refreshSequence.current;
    try {
      const [nextStatus, nextSources] = await Promise.all([
        invoke<DictStatus>('dict_status'),
        invoke<DictSourceInfo[]>('dict_sources'),
      ]);
      if (mounted.current && request === refreshSequence.current) {
        setStatus(nextStatus);
        setSources(nextSources);
      }
    } catch (error) {
      if (mounted.current && request === refreshSequence.current) setMessage(String(error));
    }
  }, []);

  useEffect(() => {
    mounted.current = true;
    void refresh();
    return () => { mounted.current = false; refreshSequence.current++; };
  }, [refresh]);

  /** Refetch sources and persist their enabled flags + order. */
  const refreshAndPersist = useCallback(async () => {
    const list = await invoke<DictSourceInfo[]>('dict_sources');
    if (mounted.current) setSources(list);
    await saveSettings({
      dictSources: list.map((source) => ({ id: source.id, enabled: source.enabled })),
    });
    await refresh();
  }, [refresh]);

  const updateSource = async (command: string, args: Record<string, unknown>) => {
    if (operation.current) return;
    operation.current = true;
    setBusy('sources');
    try { await invoke(command, args); await refreshAndPersist(); }
    catch (error) { if (mounted.current) setMessage(String(error)); }
    finally { operation.current = false; if (mounted.current) setBusy(null); }
  };
  const toggleSource = (source: DictSourceInfo) => updateSource('set_dict_source_enabled', { id: source.id, enabled: !source.enabled });
  const moveSource = async (source: DictSourceInfo, delta: number) => {
    await updateSource('move_dict_source', { id: source.id, delta });
  };

  const importCsv = async () => {
    if (operation.current) return;
    operation.current = true;
    setBusy('import');
    const release = holdAutoHide();
    try {
      const selected = await open({
        multiple: false,
        filters: [{ name: 'CSV', extensions: ['csv'] }],
      });
      if (typeof selected !== 'string') return;

      if (mounted.current) setMessage(t('settings.translation.importing'));
      const count = await invoke<number>('import_eccedict', { path: selected });
      if (mounted.current) setMessage(t('settings.translation.importedCount', { count: formatCount(count, isZh) }));
      await refresh();
    } catch (error) {
      if (mounted.current) setMessage(String(error));
    } finally {
      release();
      operation.current = false;
      if (mounted.current) setBusy(null);
    }
  };

  const downloadFull = async () => {
    if (operation.current) return;
    operation.current = true;
    let finished = false;
    setBusy('download');
    setMessage(t('settings.translation.downloadingDict'));
    const channel = new Channel<DictProgress>();
    channel.onmessage = (progress) => {
      if (finished || !mounted.current) return;
      if (progress.stage === 'downloading') {
        setProgress({ downloaded: progress.downloaded, total: progress.total ?? null });
        const mb = (progress.downloaded / 1048576).toFixed(1);
        const total = progress.total
          ? ` / ${(progress.total / 1048576).toFixed(1)} MB`
          : ' MB';
        setMessage(`${isZh ? '正在下载…' : 'Downloading…'} ${mb}${total}`);
      } else if (progress.stage === 'importing') {
        setProgress(null);
        setMessage(t('settings.translation.importing'));
      } else if (progress.stage === 'enriching') {
        setProgress(null);
        setMessage(t('settings.translation.enrichingDict'));
      } else {
        setProgress(null);
      }
    };

    try {
      const count = await invoke<number>('download_eccedict', { onProgress: channel });
      if (mounted.current) setMessage(t('settings.translation.importedCount', { count: formatCount(count, isZh) }));
      await refresh();
    } catch (error) {
      if (mounted.current) setMessage(String(error));
    } finally {
      finished = true;
      operation.current = false;
      if (mounted.current) { setProgress(null); setBusy(null); }
    }
  };

  const disabled = busy !== null;

  return (
    <div className="flex flex-col gap-2.5">
      <div className="flex items-center justify-between">
        <span className="flex items-center gap-1.5 text-[13px] font-semibold">
          <BookOpen className="h-3.5 w-3.5 text-emerald-400" />
          {t('settings.translation.dictSources')}
        </span>
        <span className="text-[10px] text-[var(--muted)]">
          {status?.installed
            ? t('settings.translation.entriesCount', { count: formatCount(status.entry_count, isZh) })
            : t('settings.translation.onlineOnly')}
        </span>
      </div>

      <p className="text-[11px] leading-relaxed text-[var(--muted)]">{t('settings.translation.localMergeHint')}</p>
      {status?.enrichment && (
        <p className="text-[11px] text-[var(--muted)]" title={status.enrichment.revision}>
          {t('settings.translation.enrichedInstalled', {
            phonetics: status.enrichment.phonetics.toLocaleString(),
            tags: status.enrichment.tags.toLocaleString(),
          })}
        </p>
      )}

      <div className="flex flex-col gap-1.5">
        {sources.map((source, index) => (
          <div
            key={source.id}
            className="flex items-start gap-2.5 rounded-[var(--r-inner)] border border-[var(--stroke)] bg-[var(--surface-2)] px-2.5 py-2"
          >
            <Switch
              checked={source.enabled}
              disabled={disabled || (!source.available && source.kind === 'online')}
              onChange={() => void toggleSource(source)}
              label={t('settings.translation.enableSource', { name: source.label })}
              className="mt-0.5"
            />
            <div className="min-w-0 flex-1 flex flex-col justify-center">
              <div className="flex flex-wrap items-center gap-1.5">
                <HoverTipText
                  text={source.label}
                  tip={source.description}
                  className="text-[12px] font-medium text-[var(--text)]"
                />
                <Pill tone={source.kind === 'online' ? 'online' : 'local'}>{source.kind}</Pill>
                {!source.available && (
                  <span className="text-[9px] text-[var(--faint)]">{t('settings.translation.notInstalled')}</span>
                )}
                {source.last_ok !== undefined && source.last_ok !== null && (
                  <span
                    className={cn(
                      'text-[9px]',
                      source.last_ok ? 'text-emerald-400' : 'text-rose-400',
                    )}
                  >
                    {source.last_ok ? `ok ${source.last_latency_ms ?? '?'}ms` : 'fail'}
                  </span>
                )}
              </div>
            </div>
            <div className="flex flex-col text-[var(--muted)]">
              <IconButton
                title={t('settings.translation.moveUp')}
                disabled={disabled || index === 0}
                onClick={() => void moveSource(source, -1)}
                className="h-4 w-4 disabled:opacity-25"
              >
                <ChevronUp className="h-3 w-3" />
              </IconButton>
              <IconButton
                title={t('settings.translation.moveDown')}
                disabled={disabled || index === sources.length - 1}
                onClick={() => void moveSource(source, 1)}
                className="h-4 w-4 disabled:opacity-25"
              >
                <ChevronDown className="h-3 w-3" />
              </IconButton>
            </div>
          </div>
        ))}
      </div>

      <div className="flex items-center gap-2">
        <Button size="sm" disabled={disabled} onClick={() => void importCsv()}>
          {busy === 'import' ? (
            <Loader2 className="h-3 w-3 animate-spin" />
          ) : (
            <Upload className="h-3 w-3" />
          )}
          {t('settings.translation.importCsv')}
        </Button>
        <Button size="sm" disabled={disabled} onClick={() => void downloadFull()}>
          {busy === 'download' ? (
            <Loader2 className="h-3 w-3 animate-spin" />
          ) : (
            <Download className="h-3 w-3" />
          )}
          {t('settings.translation.downloadFull')}
        </Button>
      </div>

      {progress && (
        <div className="h-1.5 w-full overflow-hidden rounded-full bg-[var(--surface-3)]">
          <div
            className="h-full rounded-full bg-gradient-to-r from-[var(--accent-a)] to-[var(--accent-b)] transition-all"
            style={{
              width: progress.total
                ? `${Math.min(100, (progress.downloaded / progress.total) * 100).toFixed(1)}%`
                : '100%',
            }}
          />
        </div>
      )}

      {status?.installed && (
        <p className="truncate text-[10px] text-[var(--faint)]" title={status.local_path}>
          {status.local_path}
        </p>
      )}
      {message && <p className="text-[10px] text-[var(--muted)]">{message}</p>}
    </div>
  );
};
