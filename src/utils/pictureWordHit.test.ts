import { describe, expect, it } from 'vitest';
import { clientPointToImagePoint, hitTestPictureWord } from './pictureWordHit';
import type { OcrPicture, PictureTranslation } from '../types';

const picture: OcrPicture = {
  width: 200,
  height: 100,
  data_url: 'data:image/png;base64,x',
  blocks: [
    { id: 0, text: 'The quick brown fox', x: 10, y: 10, width: 180, height: 24 },
    { id: 1, text: '你好世界', x: 10, y: 50, width: 100, height: 24 },
  ],
};

describe('clientPointToImagePoint', () => {
  it('maps points inside a letterboxed object-fit:contain box accurately', () => {
    // 2:1 image rendered inside a 400x400 box -> draw area is 400x200 at y=[100..300]
    const rect = { left: 50, top: 20, width: 400, height: 400 };
    expect(clientPointToImagePoint(50, 20, rect, 200, 100)).toBeNull();
    expect(clientPointToImagePoint(250, 220, rect, 200, 100)).toEqual({ x: 100, y: 50 });
  });
});

describe('hitTestPictureWord', () => {
  it('picks individual words horizontally across an OCR block on the original screenshot', () => {
    expect(hitTestPictureWord(picture, null, true, 18, 22)).toMatchObject({ word: 'The', sentence: 'The quick brown fox' });
    expect(hitTestPictureWord(picture, null, true, 70, 22)).toMatchObject({ word: 'quick', sentence: 'The quick brown fox' });
    expect(hitTestPictureWord(picture, null, true, 120, 22)).toMatchObject({ word: 'brown', sentence: 'The quick brown fox' });
    expect(hitTestPictureWord(picture, null, true, 180, 22)).toMatchObject({ word: 'fox', sentence: 'The quick brown fox' });
  });

  it('picks translated English words when viewing an English overlay', () => {
    const translation: PictureTranslation = {
      target_lang: 'en',
      blocks: [
        { id: 0, text: '敏捷的棕色狐狸', error: null },
        { id: 1, text: 'Hello world', error: null },
      ],
    };
    const hitEn = hitTestPictureWord(picture, translation, false, 85, 62);
    expect(hitEn).toMatchObject({ word: 'world', sentence: 'Hello world' });

    // Chinese translation block has no clickable words -> falls back to underlying English OCR block.
    const hitFallback = hitTestPictureWord(picture, translation, false, 60, 22);
    expect(hitFallback).toMatchObject({ word: 'quick', sentence: 'The quick brown fox' });
  });

  it('respects edited source text overrides and returns null outside blocks', () => {
    const hit = hitTestPictureWord(picture, null, true, 140, 22, ['Alpha Beta Gamma', '你好世界']);
    expect(hit).toMatchObject({ word: 'Gamma', sentence: 'Alpha Beta Gamma' });
    expect(hitTestPictureWord(picture, null, true, 195, 95)).toBeNull();
  });
});