import { afterEach, describe, expect, it, vi } from 'vitest';
import { holdAutoHide, isAutoHideSuppressed, resumeAutoHide, suppressAutoHide } from './autoHide';

describe('autoHide', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('suppresses auto-hide until the duration elapses', () => {
    vi.useFakeTimers();
    expect(isAutoHideSuppressed()).toBe(false);

    suppressAutoHide(1000);
    expect(isAutoHideSuppressed()).toBe(true);

    vi.advanceTimersByTime(1001);
    expect(isAutoHideSuppressed()).toBe(false);
  });

  it('keeps the dialog hold independent of move and resize suppression', () => {
    vi.useFakeTimers();
    suppressAutoHide(1000);
    const release = holdAutoHide();
    resumeAutoHide(0);
    vi.advanceTimersByTime(60_000);
    expect(isAutoHideSuppressed()).toBe(true);
    suppressAutoHide(1000);
    release();
    vi.advanceTimersByTime(500);
    expect(isAutoHideSuppressed()).toBe(true);
    vi.advanceTimersByTime(501);
    expect(isAutoHideSuppressed()).toBe(false);
  });
});
