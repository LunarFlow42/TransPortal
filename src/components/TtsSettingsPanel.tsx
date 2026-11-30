import React, { useEffect, useId, useMemo, useState } from 'react';
import {
  Download,
  Trash2,
  Play,
  Square,
  CheckCircle2,
  AlertCircle,
  Loader2,
  Sparkles,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useAppStore } from '../store/useAppStore';
import { useTtsStatus } from '../hooks/useTts';
import type { TtsEngine } from '../types';
import { Button, HoverTipText, Select } from './ui';
import { playPronunciation, stopPronunciation } from '../utils/audio';
import { cn } from '../utils/cn';

const DEFAULT_VOICE_IDS = ['af_heart', 'af_bella', 'am_adam', 'bf_emma', 'bm_george'] as const;

export const TtsSettingsPanel: React.FC<{ disabled?: boolean }> = ({ disabled }) => {
  const { t } = useTranslation();
  const engineGroupName = useId();
  const speedInputId = useId();

  const {
    ttsEngine,
    setTtsEngine,
    ttsVoice,
    setTtsVoice,
    ttsSpeed,
    setTtsSpeed,
  } = useAppStore();
  const { status, error, loading, progress, install, deleteTts } = useTtsStatus();
  const [preview, setPreview] = useState<'idle' | 'synthesizing' | 'playing'>('idle');
  const [previewError, setPreviewError] = useState<string | null>(null);

  const isInstalled = status?.installed;
  const isInstalling = Boolean(status?.installing || progress !== null);

  const voiceOptions = useMemo(() => {
    if (status?.voices && status.voices.length > 0) {
      return status.voices.map((v) => ({
        value: v.id,
        label: t(`settings.tts.voices.${v.id}`, { defaultValue: v.label }),
      }));
    }
    return DEFAULT_VOICE_IDS.map((id) => ({
      value: id,
      label: t(`settings.tts.voices.${id}`),
    }));
  }, [status?.voices, t]);

  useEffect(() => {
    setPreview('idle');
    setPreviewError(null);
    return stopPronunciation;
  }, [ttsEngine, ttsVoice, ttsSpeed]);

  const handleTogglePreview = () => {
    if (preview !== 'idle') {
      stopPronunciation();
      setPreview('idle');
      return;
    }
    setPreview('synthesizing');
    setPreviewError(null);
    const sampleText = 'Welcome to TransPortal, your local translation assistant.';
    playPronunciation(
      sampleText,
      null,
      () => setPreview('idle'),
      {
        voice: ttsVoice, speed: ttsSpeed,
        onPlaying: () => setPreview('playing'),
        onKokoroError: (reason) => {
          setPreview('idle');
          setPreviewError(t('settings.tts.previewFailed', { error: String(reason) }));
        },
      },
    );
  };

  const formatMiB = (bytes: number) => (bytes / (1024 * 1024)).toFixed(1);
  const percent =
    progress && progress.total > 0
      ? Math.min(100, Math.round((progress.downloaded / progress.total) * 100))
      : undefined;

  return (
    <div className={cn('flex flex-col gap-3', disabled && 'opacity-60 pointer-events-none')}>
      {/* 引擎切换 — 原生 radio 语义 + 统一玻璃分段样式 */}
      <div className="flex items-center justify-between gap-3 border-b border-[var(--stroke)] pb-2.5">
        <div className="flex items-center gap-1.5 text-[13px] font-medium">
          <Sparkles aria-hidden="true" className="h-3.5 w-3.5 text-amber-400 shrink-0" />
          <HoverTipText
            text={t('settings.tts.engineTitle')}
            tip={t('settings.tts.engineDesc')}
            className="text-[13px] font-medium text-[var(--text)]"
          />
        </div>
        <div
          role="radiogroup"
          aria-label={t('settings.tts.engineTitle')}
          className="inline-flex items-center gap-1 rounded-[var(--r-ctrl)] border border-[var(--stroke)] bg-[var(--surface-1)] p-0.5 text-[11px]"
        >
          {(
            [
              { id: 'kokoro_onnx', label: t('settings.tts.engineKokoro') },
              { id: 'web_speech', label: t('settings.tts.engineWebSpeech') },
            ] as { id: TtsEngine; label: string }[]
          ).map((item) => (
            <label
              key={item.id}
              className={cn(
                'relative flex min-h-6 cursor-pointer items-center rounded-[7px] px-2.5 py-1 font-medium transition-colors select-none',
                'has-[:focus-visible]:outline has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-[var(--accent-a)]',
                ttsEngine === item.id
                  ? 'bg-gradient-to-br from-[var(--accent-a)] to-[var(--accent-b)] text-white shadow-sm'
                  : 'text-[var(--muted)] hover:bg-[var(--hover)] hover:text-[var(--text)]',
              )}
            >
              <input
                type="radio"
                name={engineGroupName}
                value={item.id}
                checked={ttsEngine === item.id}
                disabled={disabled}
                onChange={() => setTtsEngine(item.id)}
                className="sr-only"
              />
              <span>{item.label}</span>
            </label>
          ))}
        </div>
      </div>

      {ttsEngine === 'kokoro_onnx' && (
        <div className="flex flex-col gap-3">
          <div className="flex items-center justify-between gap-3 rounded-[var(--r-inner)] border border-[var(--stroke)] bg-[var(--surface-1)] px-3 py-2.5">
            <div role="status" className="flex min-w-0 items-center gap-2 text-[12px]">
              {isInstalling ? (
                <>
                  <Loader2 aria-hidden="true" className="h-4 w-4 shrink-0 animate-spin text-[var(--accent-b)]" />
                  <span className="truncate font-medium text-[var(--text)]">
                    {t('settings.tts.downloading')}
                  </span>
                </>
              ) : !status && loading ? (
                <span>{t('settings.tts.checking')}</span>
              ) : isInstalled ? (
                <>
                  <CheckCircle2 aria-hidden="true" className="h-4 w-4 shrink-0 text-emerald-500" />
                  <div className="flex flex-wrap items-baseline gap-x-1.5">
                    <span className="font-medium text-[var(--text)]">{t('settings.tts.ready')}</span>
                    <span className="text-[11px] tabular-nums text-[var(--muted)]">
                      {formatMiB(status.installed_bytes)} MiB
                    </span>
                  </div>
                </>
              ) : (
                <>
                  <AlertCircle aria-hidden="true" className="h-4 w-4 shrink-0 text-amber-400" />
                  <div className="flex flex-wrap items-baseline gap-x-1.5">
                    <span className="font-medium text-[var(--text)]">
                      {t('settings.tts.notInstalled')}
                    </span>
                    {status && (
                      <span className="text-[11px] tabular-nums text-[var(--muted)]">
                        {t('settings.tts.needDownload', { mib: formatMiB(status.download_bytes) })}
                      </span>
                    )}
                  </div>
                </>
              )}
            </div>

            <div className="shrink-0">
              {isInstalling ? (
                <span className="font-mono text-[11px] tabular-nums text-[var(--accent-b)]">
                  {percent !== undefined ? `${percent}%` : t('settings.tts.preparing')}
                </span>
              ) : isInstalled ? (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  onClick={() => void deleteTts()}
                  disabled={disabled || loading || preview !== 'idle'}
                  title={t('settings.tts.uninstallTitle')}
                  className="border-rose-500/30 text-rose-400 hover:bg-rose-500/10 hover:text-rose-300"
                >
                  <Trash2 aria-hidden="true" className="h-3 w-3" />
                  <span>{t('settings.tts.uninstall')}</span>
                </Button>
              ) : (
                <Button
                  type="button"
                  size="sm"
                  variant="primary"
                  onClick={() => void install()}
                  disabled={loading || disabled}
                >
                  <Download aria-hidden="true" className="h-3 w-3" />
                  <span>{t('settings.tts.downloadInstall')}</span>
                </Button>
              )}
            </div>
          </div>

          {/* 原生 <progress> 下载进度条 */}
          {isInstalling && (
            <div className="flex flex-col gap-1.5">
              <progress
                className="tp-progress"
                aria-label={t('settings.tts.downloading')}
                max={100}
                value={percent}
              />
              {progress && (
                <div className="flex justify-between font-mono text-[10px] tabular-nums text-[var(--muted)]">
                  <span className="truncate">{progress.file || t('settings.tts.downloadingWeights')}</span>
                  <span className="shrink-0">
                    {formatMiB(progress.downloaded)} / {formatMiB(progress.total)} MiB
                  </span>
                </div>
              )}
            </div>
          )}

          {(error || previewError) && (
            <p
              role="alert"
              className="rounded-[var(--r-ctrl)] border border-rose-500/30 bg-rose-500/10 px-2.5 py-2 text-[11px] text-rose-400"
            >
              {error || previewError}
            </p>
          )}

          {/* 发音人（统一主题 Select，避免 WebView2 暗色白底原生下拉框）与语速调节 */}
          <div className="grid grid-cols-2 gap-3 pt-0.5">
            <div className="flex flex-col gap-1.5">
              <HoverTipText
                text={t('settings.tts.voiceLabel')}
                tip={t('settings.tts.voiceHint')}
                className="text-[11px] font-medium text-[var(--muted)]"
              />
              <Select
                size="sm"
                ariaLabel={t('settings.tts.voiceLabel')}
                value={ttsVoice}
                onChange={setTtsVoice}
                options={voiceOptions}
              />
            </div>

            <div className="flex flex-col gap-1.5">
              <div className="flex items-center justify-between text-[11px]">
                <label htmlFor={speedInputId} className="font-medium text-[var(--muted)]">
                  {t('settings.tts.speedLabel')}
                </label>
                <span className="font-mono tabular-nums text-[var(--text)]">
                  {ttsSpeed.toFixed(1)}x
                </span>
              </div>
              <div className="flex h-7 items-center">
                <input
                  id={speedInputId}
                  type="range"
                  min={0.6}
                  max={1.6}
                  step={0.1}
                  value={ttsSpeed}
                  onChange={(e) => setTtsSpeed(parseFloat(e.target.value))}
                  className="tp-slider focus-ring w-full rounded-full"
                />
              </div>
            </div>
          </div>

          {/* 试听 / 停止按钮与降级提示 */}
          <div className="flex items-center justify-between gap-2 border-t border-[var(--stroke)] pt-2.5">
            <HoverTipText
              text={preview === 'synthesizing' ? t('settings.tts.synthesizing') : t('settings.tts.previewHint')}
              tip={t('settings.tts.fallbackHint')}
              className="text-[11px] text-[var(--muted)] select-none font-normal"
            />
            <Button
              type="button"
              size="sm"
              variant={preview !== 'idle' ? 'primary' : 'ghost'}
              onClick={handleTogglePreview}
              disabled={disabled || (preview === 'idle' && (!isInstalled || isInstalling || loading))}
              className="shrink-0"
            >
              {preview !== 'idle' ? (
                <>
                  <Square aria-hidden="true" className="h-2.5 w-2.5 fill-current" />
                  <span>{t('settings.tts.stopPreview')}</span>
                </>
              ) : (
                <>
                  <Play aria-hidden="true" className="h-3 w-3 text-[var(--accent-b)]" />
                  <span>{t('settings.tts.previewVoice')}</span>
                </>
              )}
            </Button>
          </div>
        </div>
      )}
    </div>
  );
};
