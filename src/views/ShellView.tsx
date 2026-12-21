import React, { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { open } from '@tauri-apps/plugin-dialog';
import {
  CornerDownLeft,
  History,
  ImagePlus,
  Languages,
  Search,
  Settings,
  Monitor,
  Sparkles,
} from 'lucide-react';
import { LookupDeck } from '../components/LookupDeck';
import { OcrPanel } from '../components/OcrPanel';
import { OcrCardView } from '../components/OcrCardView';
import { AutoOcrPanel } from '../components/AutoOcrPanel';
import { StartupShortcutNotice } from '../components/ShortcutStatusPanel';
import { Button, IconButton, Select, Surface } from '../components/ui';
import appIcon from '../assets/app-icon.png';
import { useBootstrap } from '../hooks/useBootstrap';
import { useHideOnBlur } from '../hooks/useHideOnBlur';
import { useMemoryManager } from '../hooks/useMemoryManager';
import { useOcrEvents, useOcrStatus } from '../hooks/useOcr';
import { useAutoOcrEvents } from '../hooks/useAutoOcr';
import { useWindowAnimation } from '../hooks/useWindowAnimation';
import { invoke } from '@tauri-apps/api/core';
import { useShortcutStatus } from '../hooks/useShortcutStatus';
import { useTranslation } from 'react-i18next';
import { useAppStore } from '../store/useAppStore';
import { startWindowDrag } from '../utils/drag';
import { openSettingsWindow, resizeAndClampWindow } from '../utils/windows';
import { suppressAutoHide } from '../utils/autoHide';
import { stopPronunciation } from '../utils/audio';
import { ResizeHandles } from '../components/ResizeHandles';
import { saveSettings } from '../store/persistence';
import { cn } from '../utils/cn';
import type { CaptureOutcome, Density, ProviderType } from '../types';

/** Window footprint per top-card density. */
const WINDOW_SIZES: Record<Density, { width: number; height: number }> = {
  compact: { width: 460, height: 270 },
  dense: { width: 460, height: 620 },
};

const OCR_TARGET_OPTIONS = [
  { value: 'zh-CN', label: '简体中文' },
  { value: 'en', label: 'English' },
  { value: 'ja', label: '日本語' },
  { value: 'ko', label: '한국어' },
];

/**
 * `#/shell` — the ghost bubble overlay.
 *
 * Hosts the drill-down lookup deck and reacts to the global hotkey capture
 * emitted by the Rust core (`transportal://selection`).
 */
export const ShellView: React.FC = () => {
  const { t, i18n } = useTranslation();

  const providerOptions = React.useMemo(
    () => [
      { value: 'bing_free' as ProviderType, label: t('shell.providerBing') },
      { value: 'google_free' as ProviderType, label: t('shell.providerGoogle') },
      { value: 'youdao_free' as ProviderType, label: t('shell.providerYoudao') },
      { value: 'tencent_free' as ProviderType, label: t('shell.providerTencent') },
      { value: 'bilibili_index' as ProviderType, label: t('shell.providerBilibili') },
      { value: 'openai' as ProviderType, label: t('shell.providerOpenai') },
    ],
    [t],
  );

  const autoIntervalOptions = React.useMemo(
    () => [
      { value: '1000', label: t('shell.intervalSeconds', { count: 1 }) },
      { value: '2000', label: t('shell.intervalSeconds', { count: 2 }) },
      { value: '5000', label: t('shell.intervalSeconds', { count: 5 }) },
      { value: '10000', label: t('shell.intervalSeconds', { count: 10 }) },
    ],
    [t],
  );
  const applyCapture = useAppStore((state) => state.applyCapture);
  const lookupStack = useAppStore((state) => state.lookupStack);
  const history = useAppStore((state) => state.history);
  const capture = useAppStore((state) => state.capture);
  const hotkey = useAppStore((state) => state.hotkey);
  const errorMessage = useAppStore((state) => state.errorMessage);
  const ocr = useAppStore((state) => state.ocr);
  const ocrImageView = useAppStore((state) => state.ocrImageView);
  const autoOcr = useAppStore((state) => state.autoOcr);
  const ocrTarget = useAppStore((state) => state.ocrTarget);
  const [autoInterval, setAutoInterval] = useState(2000);
  const startOcr = useAppStore((state) => state.startOcr);
  const { status: ocrStatus, error: ocrStatusError, loading: ocrStatusLoading, refresh: refreshOcrStatus } = useOcrStatus();
  const ocrUnavailable = !ocrStatus?.engine.available;
  const showCaptureTools = ocrStatus?.supported !== false;
  const showMonitorTools = showCaptureTools && ocrStatus?.monitoring_supported !== false;
  const shortcuts = useShortcutStatus();
  const [dismissedShortcuts, setDismissedShortcuts] = useState('');
  const shortcutIssues = shortcuts.report?.ready
    ? shortcuts.report.shortcuts.filter((shortcut) => shortcut.error) : [];
  const issueKey = shortcutIssues.map((shortcut) => `${shortcut.id}:${shortcut.requested}:${shortcut.error}`).join('|');
  const showShortcutNotice = Boolean(issueKey && issueKey !== dismissedShortcuts);

  const topNode = lookupStack.length > 0 ? lookupStack[lookupStack.length - 1] : null;
  const topDensity: Density = topNode?.density ?? 'compact';
  const hasContent = lookupStack.length > 0;

  const [customSize, setCustomSize] = useState<{ width: number; height: number } | null>(() => {
    try {
      const saved = localStorage.getItem('transportal_custom_shell_size');
      if (saved) {
        const parsed = JSON.parse(saved);
        if (parsed && typeof parsed.width === 'number' && typeof parsed.height === 'number') {
          return parsed;
        }
      }
    } catch {}
    return null;
  });
  const isManualResizingRef = React.useRef(false);
  const scaleFactorRef = React.useRef(1);
  const contentRef = React.useRef<HTMLDivElement>(null);
  const [measuredContentHeight, setMeasuredContentHeight] = useState<number | null>(null);
  const inputRef = React.useRef<HTMLInputElement>(null);
  const [manualInput, setManualInput] = useState('');
  const [notice, setNotice] = useState<string | null>(null);
  const noticeTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const tabPressTimeRef = React.useRef<number | null>(null);
  const tabInitialStateRef = React.useRef<boolean>(false);

  useHideOnBlur();
  const { stage, dismiss } = useWindowAnimation();
  const smoothTransitions = useAppStore((state) => state.smoothTransitions);
  useMemoryManager();
  useBootstrap(false);
  useOcrEvents();
  useAutoOcrEvents();

  useEffect(() => {
    let focusTimer: ReturnType<typeof setTimeout> | null = null;
    const unlistenFocus = listen('transportal://focus-input', () => {
      useAppStore.getState().clearLookup();
      setManualInput('');
      if (focusTimer) clearTimeout(focusTimer);
      focusTimer = setTimeout(() => inputRef.current?.focus(), 50);
    });
    const unlistenClip = listen<string>('transportal://clipboard-text', (event) => {
      if (event.payload?.trim()) {
        void useAppStore.getState().processText(event.payload.trim());
      }
    });
    const unlistenNotice = listen<string>('transportal://notice', (event) => {
      if (event.payload) {
        setNotice(event.payload);
        if (noticeTimerRef.current) clearTimeout(noticeTimerRef.current);
        noticeTimerRef.current = setTimeout(() => {
          setNotice(null);
        }, 4000);
      }
    });
    return () => {
      if (focusTimer) clearTimeout(focusTimer);
      if (noticeTimerRef.current) clearTimeout(noticeTimerRef.current);
      void unlistenFocus.then((dispose) => dispose()).catch(() => {});
      void unlistenClip.then((dispose) => dispose()).catch(() => {});
      void unlistenNotice.then((dispose) => dispose()).catch(() => {});
    };
  }, []);

  const handleResizeMouseDown = (e: React.MouseEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    // Mark manual resizing immediately so auto-resize effects don't race
    isManualResizingRef.current = true;
    suppressAutoHide();
    void getCurrentWindow()
      .startResizeDragging('SouthEast')
      .catch((err) => console.error('startResizeDragging failed:', err));
  };

  const handleResizeDoubleClick = (e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
    setCustomSize(null);
    try {
      localStorage.removeItem('transportal_custom_shell_size');
    } catch {}
  };

  useEffect(() => {
    if (!contentRef.current || !hasContent) {
      setMeasuredContentHeight(null);
      return;
    }
    const updateHeight = () => {
      if (contentRef.current) {
        const h = contentRef.current.scrollHeight || contentRef.current.offsetHeight;
        if (h > 0) setMeasuredContentHeight(Math.round(h));
      }
    };
    updateHeight();
    const observer = new ResizeObserver(() => updateHeight());
    observer.observe(contentRef.current);
    return () => observer.disconnect();
  }, [hasContent, topDensity, topNode?.id, topNode?.status, topNode?.translation]);

  useEffect(() => {
    const window = getCurrentWindow();
    const toLogical = (size: { width: number; height: number }, factor: number) => {
      const logical = { width: Math.round(size.width / factor), height: Math.round(size.height / factor) };
      return logical.width >= 320 && logical.height >= 120 ? logical : null;
    };

    // Covers the corner grip and native edge resizing alike. While the user
    // drags, auto-fit must not fight the OS; the final size becomes sticky.
    // (Auto-hide is held for the whole interaction by useHideOnBlur.)
    const unlistenResizing = listen<boolean>('transportal://shell-resizing', async ({ payload: resizing }) => {
      if (resizing) {
        isManualResizingRef.current = true;
        scaleFactorRef.current = await window.scaleFactor().catch(() => 1);
        return;
      }
      try {
        const [size, factor] = await Promise.all([window.innerSize(), window.scaleFactor()]);
        const next = toLogical(size, factor);
        if (next) {
          setCustomSize(next);
          try {
            localStorage.setItem('transportal_custom_shell_size', JSON.stringify(next));
          } catch {}
        }
      } catch {
      } finally {
        isManualResizingRef.current = false;
      }
    });

    const unlistenResized = window.onResized(({ payload: size }) => {
      if (!isManualResizingRef.current) return;
      const next = toLogical(size, scaleFactorRef.current || 1);
      if (next) setCustomSize(next);
    });

    return () => {
      void unlistenResizing.then((dispose) => dispose()).catch(() => {});
      void unlistenResized.then((dispose) => dispose()).catch(() => {});
    };
  }, []);

  useEffect(() => {
    const unlisten = listen<CaptureOutcome>('transportal://selection', (event) => {
      applyCapture(event.payload);
    });
    return () => {
      void unlisten.then((dispose) => dispose()).catch(() => {});
    };
  }, [applyCapture]);

  useEffect(() => {
    if (isManualResizingRef.current) return;

    if (showShortcutNotice) {
      const noticeHeight = Math.min(480, Math.max(260, 180 + shortcutIssues.length * 75));
      void resizeAndClampWindow(460, noticeHeight);
      return;
    }
    if (hasContent) {
      // Has lookup content:
      if (customSize) {
        void resizeAndClampWindow(customSize.width, customSize.height);
        return;
      }

      // Auto-fit height based on measured content:
      const targetWidth = 460;
      const contentH = measuredContentHeight ?? (topDensity === 'dense' ? 520 : 250);
      const targetHeight = Math.min(650, Math.max(180, Math.ceil(contentH) + 2));
      void resizeAndClampWindow(targetWidth, targetHeight);
      return;
    }

    if (ocr?.stage === 'ready' && ocr.mode === 'card') {
      const cardWidth = customSize ? Math.max(680, customSize.width) : 740;
      const cardHeight = customSize ? Math.max(480, customSize.height) : 520;
      void resizeAndClampWindow(cardWidth, cardHeight);
      return;
    }

    if (autoOcr || (ocrImageView && ocr?.picture)) {
      void resizeAndClampWindow(760, 680);
      return;
    }
    if (ocr?.stage === 'ready') {
      void resizeAndClampWindow(460, 400);
      return;
    }
    if (ocr) {
      void resizeAndClampWindow(WINDOW_SIZES.compact.width, WINDOW_SIZES.compact.height);
      return;
    }

    const idleWidth = customSize ? Math.max(460, customSize.width) : 460;
    void resizeAndClampWindow(idleWidth, 310);
  }, [
    customSize,
    measuredContentHeight,
    topDensity,
    ocr?.stage,
    ocr?.mode,
    ocrImageView,
    Boolean(autoOcr),
    hasContent,
    showShortcutNotice,
    shortcutIssues.length,
  ]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const store = useAppStore.getState();
      const isEditing =
        event.target instanceof HTMLInputElement ||
        event.target instanceof HTMLTextAreaElement ||
        event.target instanceof HTMLSelectElement;

      if (!isEditing && (event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'a') {
        event.preventDefault();
        void openSettingsWindow();
        return;
      }

      if (
        !isEditing &&
        !event.ctrlKey &&
        !event.altKey &&
        !event.metaKey &&
        event.key === 'Tab' &&
        store.lookupStack.length === 0 &&
        (store.ocr?.picture || store.autoOcr?.frame?.picture)
      ) {
        event.preventDefault();
        if (event.repeat) return;
        tabPressTimeRef.current = Date.now();
        tabInitialStateRef.current = store.ocrPictureOriginal;
        store.setOcrPictureOriginal(!store.ocrPictureOriginal);
        return;
      }

      if ((event.ctrlKey || event.metaKey) && event.shiftKey && event.key.toLowerCase() === 't') {
        event.preventDefault();
        store.togglePinned();
        return;
      }

      if ((event.ctrlKey || event.metaKey) && !event.shiftKey && event.key.toLowerCase() === 'r') {
        event.preventDefault();
        const topNode = store.lookupStack.length > 0 ? store.lookupStack[store.lookupStack.length - 1] : null;
        if (topNode) void store.processText(topNode.text);
        return;
      }

      if (event.altKey && event.key === 'ArrowLeft') {
        event.preventDefault();
        if (store.lookupStack.length > 1) {
          store.popLookup();
        } else if (store.lookupStack.length === 1 && (store.ocr || store.autoOcr)) {
          store.returnToCapture();
          stopPronunciation();
        } else {
          store.navigateHistory('prev');
        }
        return;
      }

      if ((event.ctrlKey || event.metaKey) && !event.shiftKey && event.key.toLowerCase() === 'p') {
        event.preventDefault();
        store.navigateHistory('prev');
        return;
      }

      if (((event.ctrlKey || event.metaKey) && !event.shiftKey && event.key.toLowerCase() === 'n') || (event.altKey && event.key === 'ArrowRight')) {
        event.preventDefault();
        store.navigateHistory('next');
        return;
      }

      if (event.key === 'Escape') {
        event.preventDefault();
        if (showShortcutNotice) {
          setDismissedShortcuts(issueKey);
          return;
        }
        if (store.lookupStack.length > 0) {
          if (store.lookupStack.length > 1) {
            store.popLookup();
          } else if (store.ocr || store.autoOcr) {
            store.returnToCapture();
            stopPronunciation();
          } else {
            store.clearLookup();
            stopPronunciation();
            void dismiss({ force: true });
          }
          return;
        }
        if (store.autoOcr) {
          if (store.autoOcr.active) {
            void invoke('stop_auto_ocr', { discard: false });
          } else {
            void invoke('stop_auto_ocr', { discard: true });
            void dismiss({ force: true });
          }
          return;
        }
        if (store.ocr) {
          store.cancelOcr();
          void dismiss({ force: true });
          return;
        }
        stopPronunciation();
        void dismiss({ force: true });
        return;
      }


    };

    const onKeyUp = (event: KeyboardEvent) => {
      if (event.key === 'Tab' && tabPressTimeRef.current !== null) {
        event.preventDefault();
        const duration = Date.now() - tabPressTimeRef.current;
        const initial = tabInitialStateRef.current;
        tabPressTimeRef.current = null;
        if (duration >= 250) {
          useAppStore.getState().setOcrPictureOriginal(initial);
        }
      }
    };

    const onBlur = () => {
      if (tabPressTimeRef.current !== null) {
        const initial = tabInitialStateRef.current;
        tabPressTimeRef.current = null;
        useAppStore.getState().setOcrPictureOriginal(initial);
      }
    };

    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('keyup', onKeyUp);
    window.addEventListener('blur', onBlur);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('keyup', onKeyUp);
      window.removeEventListener('blur', onBlur);
    };
  }, [showShortcutNotice, issueKey]);

  const hotkeyParts = hotkey.split('+');
  const shortcutKey = (id: string) =>
    shortcuts.report?.shortcuts.find((shortcut) => shortcut.id === id || (id === 'ocr_search' && shortcut.id === 'ocr_text'))?.active;
  const withKey = (label: string, id: string) => {
    const key = shortcutKey(id);
    return key ? `${key}：${label}` : label;
  };
  const pickImage = async () => {
    try {
      const path = await open({ multiple: false, directory: false,
        filters: [{ name: i18n.language.startsWith('zh') ? '图片' : 'Image', extensions: ['png', 'jpg', 'jpeg', 'bmp', 'webp', 'tif', 'tiff'] }],
      });
      if (typeof path === 'string') await useAppStore.getState().startImageOcr(path);
    } catch (error) {
      useAppStore.setState({ errorMessage: String(error) });
    }
  };

  const prefersReducedMotion =
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const isResizing = isManualResizingRef.current;
  const showTransition = smoothTransitions && !isResizing && !prefersReducedMotion;

  const animationStyle: React.CSSProperties = showTransition
    ? stage === 'entering' || stage === 'entered'
      ? {
          opacity: 1,
          transform: 'scale(1) translateY(0px)',
          transition:
            'opacity 120ms cubic-bezier(0.16, 1, 0.3, 1), transform 120ms cubic-bezier(0.16, 1, 0.3, 1)',
        }
      : {
          opacity: 0,
          transform: 'scale(0.97) translateY(4px)',
          transition:
            'opacity 100ms cubic-bezier(0.4, 0, 1, 1), transform 100ms cubic-bezier(0.4, 0, 1, 1)',
          pointerEvents: 'none',
        }
    : {
        opacity: 1,
        transform: 'none',
        transition: 'none',
      };

  const provider = useAppStore((state) => state.provider);
  const setProvider = useAppStore((state) => state.setProvider);

  return (
    <div
      style={animationStyle}
      className={cn(
        'relative flex h-full w-full select-none flex-col items-center bg-transparent overflow-hidden',
        hasContent ? 'justify-start' : 'justify-center',
      )}
    >
      <ResizeHandles onResizeStart={() => { isManualResizingRef.current = true; }} />
      {showShortcutNotice ? (
        <StartupShortcutNotice issues={shortcutIssues} retrying={shortcuts.retrying} error={shortcuts.error}
          onRetry={() => void shortcuts.retry()} onDismiss={() => setDismissedShortcuts(issueKey)} />
      ) : hasContent ? (
        <div ref={contentRef} className={cn('w-full', customSize && 'h-full flex flex-col')}>
          <LookupDeck fillHeight={Boolean(customSize)} />
        </div>
      ) : autoOcr ? (
        <AutoOcrPanel event={autoOcr} />
      ) : ocr ? (
        ocr.stage === 'ready' && ocr.mode === 'card' ? (
          <OcrCardView key={ocr.id} event={ocr} />
        ) : (
          <OcrPanel key={ocr.id} event={ocr} />
        )
      ) : (
        <Surface className="w-full px-5 py-4 text-center">
          <div
            onMouseDown={startWindowDrag}
            className="flex cursor-grab active:cursor-grabbing items-center justify-between pb-1.5"
          >
            <div className="flex items-center gap-1.5">
              <img
                src={appIcon}
                alt="TransPortal"
                className="h-4.5 w-4.5 rounded object-cover shadow-[0_2px_8px_rgba(34,211,238,0.3)] select-none"
              />


              <span className="text-[11px] font-semibold tracking-wide text-[var(--text)]">TransPortal</span>
              <span className="text-[10px] text-[var(--faint)]">/</span>
              <Select
                size="xs"
                value={provider}
                onChange={(next) => {
                  const p = next as ProviderType;
                  setProvider(p);
                  void saveSettings({ provider: p });
                }}
                options={providerOptions}
                title={t('settings.translation.providers')}
              />
            </div>
            <IconButton
              aria-label={t('settings.title')}
              title={t('settings.title')}
              onClick={() => void openSettingsWindow()}
            >
              <Settings aria-hidden="true" className="h-3.5 w-3.5" />
            </IconButton>
          </div>

          <div className="my-2.5 w-full">
            <div className="relative flex w-full items-center rounded-[var(--r-ctrl)] border border-[var(--stroke)] bg-[var(--surface-2)] transition-colors focus-within:border-[var(--accent-b)] focus-within:bg-[var(--surface-3)]">
              <Search className="pointer-events-none ml-2.5 h-3.5 w-3.5 shrink-0 text-[var(--muted)]" />
              <input
                ref={inputRef}
                type="text"
                aria-label={t('shell.placeholder')}
                value={manualInput}
                onChange={(e) => setManualInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && manualInput.trim()) {
                    e.preventDefault();
                    void useAppStore.getState().processText(manualInput.trim());
                    setManualInput('');
                  }
                }}
                placeholder={t('shell.placeholder')}
                className="w-full flex-1 bg-transparent px-2.5 py-1.5 text-xs text-[var(--text)] placeholder:text-[var(--faint)] outline-none"
              />
              {manualInput.length > 0 && (
                <button
                  type="button"
                  aria-label={t('shell.clearInput')}
                  onClick={() => {
                    setManualInput('');
                    inputRef.current?.focus();
                  }}
                  title={t('shell.clearInput')}
                  className="focus-ring mr-1.5 flex h-5 w-5 shrink-0 items-center justify-center rounded-full text-[var(--muted)] hover:bg-[var(--hover)] hover:text-[var(--text)] cursor-pointer transition-colors"
                >
                  <span aria-hidden="true" className="text-xs leading-none">×</span>
                </button>
              )}
              <button
                type="button"
                onClick={() => {
                  if (manualInput.trim()) {
                    void useAppStore.getState().processText(manualInput.trim());
                    setManualInput('');
                  }
                }}
                title={t('shell.enterSubmit')}
                className="mr-2 flex shrink-0 items-center gap-0.5 rounded border border-[var(--stroke)] bg-[var(--surface-3)] px-1.5 py-0.5 font-mono text-[9px] text-[var(--muted)] hover:text-[var(--text)] cursor-pointer select-none transition-colors"
              >
                <span>Enter</span>
                <CornerDownLeft className="h-2.5 w-2.5" />
              </button>
            </div>
          </div>

          {hotkey && (
            <p className="text-[11px] text-[var(--muted)]">
              {t('shell.selectWordHintPrefix')}
              {hotkeyParts.map((part, index) => (
                <React.Fragment key={part}>
                  {index > 0 && ' + '}
                  <kbd className="rounded-[4px] border border-[var(--stroke)] bg-[var(--surface-2)] px-1 py-0.5 font-mono text-[10px] text-[var(--text)]">
                    {part}
                  </kbd>
                </React.Fragment>
              ))}{' '}
              {t('shell.selectWordHintSuffix')}
            </p>
          )}

          {history.length > 0 && (
            <div className="mt-2.5 flex flex-wrap items-center justify-center gap-1.5 max-w-full">
              <span className="text-[10px] text-[var(--faint)] flex items-center gap-1">
                <History className="h-2.5 w-2.5" />
                {t('shell.recentQueries')}:
              </span>

              {history.slice(-4).reverse().map((item, idx) => (
                <button
                  key={idx}
                  type="button"
                  onClick={() => void useAppStore.getState().processText(item)}
                  className="rounded bg-[var(--surface-2)] hover:bg-[var(--surface-3)] px-1.5 py-0.5 text-[10.5px] text-[var(--muted)] hover:text-[var(--text)] transition-colors truncate max-w-[130px] cursor-pointer border border-[var(--stroke)]"
                  title={item}
                >
                  {item}
                </button>
              ))}
            </div>
          )}

          <div className="mt-3.5 flex flex-col gap-2 border-t border-[var(--stroke)] pt-3">
            <div className={ocrStatusError ? 'flex items-center justify-center gap-2' : 'sr-only'}>
              <span role="status" className="text-[11px] text-rose-400">{ocrStatusError}</span>
              {ocrStatusError && (
                <Button type="button" size="sm" disabled={ocrStatusLoading} onClick={() => void refreshOcrStatus()}>
                  {t(ocrStatusLoading ? 'common.loading' : 'common.retry')}
                </Button>
              )}
            </div>
            {!ocrStatus && !ocrStatusError && (
              <p className="text-[11px] text-[var(--muted)]">{t('shell.ocrInitializing')}</p>
            )}
            {ocrStatus?.compositor_selection && <p className="text-[11px] text-[var(--muted)]">{t('shell.portalCaptureHint')}</p>}
            {showCaptureTools && (
              <div className="flex flex-wrap items-center justify-center gap-1.5">
                <span className="mr-0.5 text-[10px] font-semibold text-[var(--faint)]">{t('shell.ocrGroup')}</span>
                <Button
                  size="sm"
                  variant="primary"
                  title={withKey(t('shell.ocrCardTip'), 'ocr_card')}
                  disabled={ocrUnavailable}
                  onClick={() => void startOcr('card')}
                >
                  <Languages className="h-3.5 w-3.5" />{t('shell.ocrCard')}
                </Button>
                <Button
                  size="sm"
                  title={withKey(t('shell.ocrPictureTip'), 'ocr_picture')}
                  disabled={ocrUnavailable}
                  onClick={() => void startOcr('picture')}
                >
                  <Sparkles className="h-3.5 w-3.5" />{t('shell.ocrPicture')}
                </Button>
                <Button
                  size="sm"
                  title={withKey(t('shell.ocrSearchTip'), 'ocr_search')}
                  disabled={ocrUnavailable}
                  onClick={() => void startOcr('search')}
                >
                  <Search className="h-3.5 w-3.5" />{t('shell.ocrSearch')}
                </Button>
              </div>
            )}

            <div className="flex flex-wrap items-center justify-center gap-1.5">
              <span className="mr-0.5 text-[10px] font-semibold text-[var(--faint)]">{t('shell.extGroup')}</span>
              <Button
                size="sm"
                title={t('shell.openImageTip')}
                disabled={ocrUnavailable}
                onClick={() => void pickImage()}
              >
                <ImagePlus className="h-3.5 w-3.5" />{t('shell.openImage')}
              </Button>
              {showMonitorTools && (
                <>
                  <Button
                    size="sm"
                    title={t('shell.autoMonitorTip')}
                    disabled={ocrUnavailable}
                    onClick={() => void useAppStore.getState().startAutoOcr(autoInterval)}
                  >
                    <Monitor className="h-3.5 w-3.5" />{t('shell.autoMonitor')}
                  </Button>
                  <Select
                    size="xs"
                    ariaLabel={t('shell.autoIntervalLabel')}
                    value={String(autoInterval)}
                    onChange={(val) => setAutoInterval(Number(val))}
                    options={autoIntervalOptions}
                    disabled={ocrUnavailable}
                    title={t('shell.autoIntervalTip')}
                  />
                  <Select
                    size="xs"
                    ariaLabel={t('shell.ocrTargetLabel')}
                    value={ocrTarget}
                    onChange={(val) => useAppStore.setState({ ocrTarget: val })}
                    options={OCR_TARGET_OPTIONS}
                    disabled={ocrUnavailable}
                    title={t('shell.ocrTargetLabel')}
                  />
                </>
              )}
            </div>
          </div>

          {capture?.error && (
            <p className="mt-2 text-[11px] text-rose-400">{capture.error}</p>
          )}
        </Surface>
      )}

      {/* 边缘直角拉伸手柄 (Resize Grip) */}
      {hasContent && (
        <div
          onMouseDown={handleResizeMouseDown}
          onDoubleClick={handleResizeDoubleClick}
          title={t('shell.resizeGripTip')}
          className="group absolute bottom-0.5 right-0.5 z-50 flex h-4 w-4 cursor-se-resize items-end justify-end p-0.5 select-none"
        >
          <svg
            width="8"
            height="8"
            viewBox="0 0 8 8"
            className="text-[var(--faint)] opacity-40 transition-opacity group-hover:opacity-100 group-hover:text-[var(--accent-b)]"
          >
            <line x1="7" y1="1" x2="1" y2="7" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" />
            <line x1="7" y1="4" x2="4" y2="7" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" />
            <line x1="7" y1="7" x2="7" y2="7" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
          </svg>
        </div>
      )}

      {notice && (
        <div className="fixed top-2 z-50 flex max-w-[90%] items-center gap-1.5 rounded-[var(--r-ctrl)] border border-amber-500/40 bg-amber-950/90 px-3 py-1.5 text-xs text-amber-200 shadow-lg backdrop-blur-md">
          <span>{notice}</span>
          <button
            type="button"
            onClick={() => setNotice(null)}
            className="ml-1 text-amber-400/70 hover:text-amber-200 cursor-pointer"
          >
            ×
          </button>
        </div>
      )}

      {errorMessage && (
        <div className="mt-2 rounded-[var(--r-ctrl)] border border-rose-500/30 bg-rose-500/20 px-2.5 py-1 text-[11px] text-rose-300">
          {errorMessage}
        </div>
      )}
    </div>
  );
};
