import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { isAudioPlaying, playPronunciation, stopPronunciation } from './audio';
import { useAppStore } from '../store/useAppStore';
import { invoke } from '@tauri-apps/api/core';

vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...await importOriginal<typeof import('@tauri-apps/api/core')>(), invoke: vi.fn(),
}));

class MockSpeechSynthesisUtterance {
  text: string;
  lang = '';
  rate = 1;
  voice: { name: string; lang: string } | null = null;
  onend: (() => void) | null = null;
  onerror: (() => void) | null = null;
  constructor(text: string) {
    this.text = text;
  }
}

describe('Audio playback & pronunciation tests', () => {
  const originalWindow = globalThis.window;

  beforeEach(() => {
    stopPronunciation();
    useAppStore.setState({
      ttsEngine: 'web_speech',
      ttsVoice: 'af_heart',
      ttsSpeed: 1.0,
    });
  });

  afterEach(() => {
    globalThis.window = originalWindow;
    vi.unstubAllGlobals();
    vi.mocked(invoke).mockReset();
  });

  it('reports false when no audio or speech is playing', () => {
    expect(isAudioPlaying()).toBe(false);
  });

  it('stops active pronunciation without throwing', () => {
    expect(() => stopPronunciation()).not.toThrow();
    expect(isAudioPlaying()).toBe(false);
  });

  it('reports a missing FP16 model during preview without replacing it with system speech', async () => {
    useAppStore.setState({ ttsEngine: 'kokoro_onnx' });
    const speak = vi.fn();
    vi.stubGlobal('window', { speechSynthesis: { cancel: vi.fn(), speak } });
    vi.mocked(invoke).mockRejectedValueOnce('model_fp16.onnx missing');
    const onKokoroError = vi.fn();
    playPronunciation('Preview.', null, vi.fn(), { onKokoroError });
    await vi.waitFor(() => expect(onKokoroError).toHaveBeenCalledWith('model_fp16.onnx missing'));
    expect(invoke).toHaveBeenCalledWith('tts_synthesize', { text: 'Preview.', voice: 'af_heart', speed: 1 });
    expect(speak).not.toHaveBeenCalled();
  });

  it('still uses system speech for ordinary pronunciation when the local model is missing', async () => {
    useAppStore.setState({ ttsEngine: 'kokoro_onnx' });
    const speak = vi.fn();
    vi.stubGlobal('window', { speechSynthesis: { cancel: vi.fn(), speak, getVoices: () => [] } });
    vi.stubGlobal('SpeechSynthesisUtterance', MockSpeechSynthesisUtterance);
    vi.mocked(invoke).mockRejectedValueOnce('model_fp16.onnx missing');
    playPronunciation('Hello.', null, vi.fn());
    await vi.waitFor(() => expect(speak).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ text: 'Hello.' })));
  });

  it('does not start late WAV playback after stopping a pending synthesis', async () => {
    useAppStore.setState({ ttsEngine: 'kokoro_onnx' });
    let finish!: (bytes: ArrayBuffer) => void;
    const pending = new Promise<ArrayBuffer>((resolve) => { finish = resolve; });
    vi.mocked(invoke).mockReturnValueOnce(pending);
    const audio = vi.fn();
    vi.stubGlobal('Audio', audio);
    const error = vi.fn();
    playPronunciation('Preview.', null, vi.fn(), { onKokoroError: error });
    expect(isAudioPlaying()).toBe(true);
    stopPronunciation();
    finish(new ArrayBuffer(44));
    await pending;
    expect(audio).not.toHaveBeenCalled();
    expect(error).not.toHaveBeenCalled();
    expect(isAudioPlaying()).toBe(false);
  });

  it('obsolete system speech events cannot finish or clear a newer utterance', () => {
    const speak = vi.fn();
    vi.stubGlobal('SpeechSynthesisUtterance', MockSpeechSynthesisUtterance);
    vi.stubGlobal('window', { speechSynthesis: { speak, cancel: vi.fn(), getVoices: () => [], speaking: true } });
    const firstEnd = vi.fn(), secondEnd = vi.fn();
    playPronunciation('first', null, firstEnd);
    const first = speak.mock.calls[0][0] as MockSpeechSynthesisUtterance;
    playPronunciation('second', null, secondEnd);
    first.onend?.(); first.onerror?.();
    expect(firstEnd).not.toHaveBeenCalled();
    expect(isAudioPlaying()).toBe(true);
    const second = speak.mock.calls[1][0] as MockSpeechSynthesisUtterance;
    second.onend?.(); second.onerror?.();
    expect(secondEnd).toHaveBeenCalledOnce();
    expect(isAudioPlaying()).toBe(false);
  });

  it('preserves bytes from JSON IPC and reports media decoder errors once', async () => {
    const bytes = [82, 73, 70, 70, 0, 255];
    vi.mocked(invoke).mockResolvedValueOnce(bytes);
    const createUrl = vi.spyOn(URL, 'createObjectURL');
    vi.stubGlobal('Audio', class {
      error = { code: 4, message: 'WAV decoder failed' };
      onerror: (() => void) | null = null;
      play() {
        this.onerror?.();
        return Promise.reject(new Error(this.error.message));
      }
    });
    const error = vi.fn();
    const onEnd = vi.fn();
    try {
      playPronunciation('Preview.', null, onEnd, { onKokoroError: error });
      await vi.waitFor(() => expect(error).toHaveBeenCalledExactlyOnceWith('WAV decoder failed'));
      const blob = createUrl.mock.calls[0][0] as Blob;
      expect(Array.from(new Uint8Array(await blob.arrayBuffer()))).toEqual(bytes);
      expect(onEnd).not.toHaveBeenCalled();
    } finally {
      createUrl.mockRestore();
    }
  });

  it('falls back to Web Speech with female voice preference', () => {
    const speakMock = vi.fn();
    const cancelMock = vi.fn();
    const mockVoices = [
      { name: 'Microsoft David Desktop - English (United States)', lang: 'en-US' },
      { name: 'Microsoft Zira Desktop - English (United States)', lang: 'en-US' },
    ];

    const mockWindow = {
      speechSynthesis: {
        speak: speakMock,
        cancel: cancelMock,
        speaking: false,
        pending: false,
        getVoices: () => mockVoices,
      },
    };

    // @ts-expect-error Mock window and utterance in test environment
    globalThis.window = mockWindow;
    // @ts-expect-error Mock SpeechSynthesisUtterance
    globalThis.SpeechSynthesisUtterance = MockSpeechSynthesisUtterance;

    const onEnd = vi.fn();
    playPronunciation('Hello world', null, onEnd, { voice: 'af_heart' });

    expect(cancelMock).toHaveBeenCalled();
    expect(speakMock).toHaveBeenCalledTimes(1);

    const utterance = speakMock.mock.calls[0][0] as MockSpeechSynthesisUtterance;
    expect(utterance.text).toBe('Hello world');
    expect(utterance.lang).toBe('en-US');
    expect(utterance.voice?.name).toBe('Microsoft Zira Desktop - English (United States)');
  });

  it('falls back to male Web Speech when male voice is selected', () => {
    const speakMock = vi.fn();
    const cancelMock = vi.fn();
    const mockVoices = [
      { name: 'Microsoft David Desktop - English (United States)', lang: 'en-US' },
      { name: 'Microsoft Zira Desktop - English (United States)', lang: 'en-US' },
    ];

    const mockWindow = {
      speechSynthesis: {
        speak: speakMock,
        cancel: cancelMock,
        speaking: false,
        pending: false,
        getVoices: () => mockVoices,
      },
    };

    // @ts-expect-error Mock window and utterance in test environment
    globalThis.window = mockWindow;
    // @ts-expect-error Mock SpeechSynthesisUtterance
    globalThis.SpeechSynthesisUtterance = MockSpeechSynthesisUtterance;

    const onEnd = vi.fn();
    playPronunciation('Hello world', null, onEnd, { voice: 'am_adam' });

    expect(speakMock).toHaveBeenCalledTimes(1);
    const utterance = speakMock.mock.calls[0][0] as MockSpeechSynthesisUtterance;
    expect(utterance.voice?.name).toBe('Microsoft David Desktop - English (United States)');
  });
});
