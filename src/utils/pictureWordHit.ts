import type { OcrBlock, OcrPicture, PictureTranslation } from '../types';
import { normalizeLookupWord, tokenizeSentence } from './tokenize';

export interface PictureWordHit {
  word: string;
  sentence: string;
  block: OcrBlock;
}

/**
 * Convert a viewport mouse point into image pixel coordinates on a `<canvas>`
 * rendered with `object-fit: contain` (works under CSS zoom/pan transforms
 * because `getBoundingClientRect()` already reflects the transformed box).
 */
export function clientPointToImagePoint(
  clientX: number,
  clientY: number,
  rect: Pick<DOMRect, 'left' | 'top' | 'width' | 'height'>,
  imageWidth: number,
  imageHeight: number,
): { x: number; y: number } | null {
  if (rect.width <= 0 || rect.height <= 0 || imageWidth <= 0 || imageHeight <= 0) return null;
  const imageAspect = imageWidth / imageHeight;
  const boxAspect = rect.width / rect.height;
  let drawWidth = rect.width;
  let drawHeight = rect.height;
  let offsetX = 0;
  let offsetY = 0;

  if (boxAspect > imageAspect) {
    drawWidth = rect.height * imageAspect;
    offsetX = (rect.width - drawWidth) / 2;
  } else if (boxAspect < imageAspect) {
    drawHeight = rect.width / imageAspect;
    offsetY = (rect.height - drawHeight) / 2;
  }

  const relX = clientX - rect.left - offsetX;
  const relY = clientY - rect.top - offsetY;
  if (relX < 0 || relY < 0 || relX > drawWidth || relY > drawHeight) return null;

  return {
    x: (relX / drawWidth) * imageWidth,
    y: (relY / drawHeight) * imageHeight,
  };
}

function tokenWeight(text: string): number {
  let weight = 0;
  for (const ch of text) {
    if (/\s/.test(ch)) weight += 0.55;
    else if (ch.charCodeAt(0) > 0x2e80) weight += 1.8;
    else weight += 1;
  }
  return Math.max(weight, 0.25);
}

function pickWordFromLine(line: string, ratioX: number): string | null {
  const tokens = tokenizeSentence(line);
  const weights = tokens.map((token) => tokenWeight(token.text));
  const total = weights.reduce((sum, w) => sum + w, 0);
  if (total <= 0) return null;

  const target = Math.min(1, Math.max(0, ratioX)) * total;
  let cursor = 0;
  let bestWord: string | null = null;
  let bestDistance = Number.POSITIVE_INFINITY;

  for (let i = 0; i < tokens.length; i++) {
    const start = cursor;
    const end = cursor + weights[i];
    cursor = end;
    if (!tokens[i].isWord) continue;
    const word = normalizeLookupWord(tokens[i].text);
    if (!word) continue;
    if (target >= start && target <= end) return word;
    const distance = target < start ? start - target : target - end;
    if (distance < bestDistance) {
      bestDistance = distance;
      bestWord = word;
    }
  }
  return bestWord;
}

function pickWordInBlock(text: string, block: OcrBlock, imgX: number, imgY: number): string | null {
  const lines = text.replace(/\r\n?/g, '\n').split('\n').filter((line) => line.length > 0);
  if (lines.length === 0) return null;
  const ratioY = block.height > 0 ? Math.min(0.9999, Math.max(0, (imgY - block.y) / block.height)) : 0;
  const lineIndex = Math.min(lines.length - 1, Math.floor(ratioY * lines.length));
  const ratioX = block.width > 0 ? (imgX - block.x) / block.width : 0;

  const direct = pickWordFromLine(lines[lineIndex], ratioX);
  if (direct) return direct;

  for (const line of lines) {
    const fallback = pickWordFromLine(line, ratioX);
    if (fallback) return fallback;
  }
  return null;
}

function findBlockAt(blocks: OcrBlock[], imgX: number, imgY: number): { block: OcrBlock; index: number } | null {
  const match = (pad: number) => {
    let best: { block: OcrBlock; index: number; area: number } | null = null;
    for (let index = 0; index < blocks.length; index++) {
      const block = blocks[index];
      if (
        imgX >= block.x - pad &&
        imgX <= block.x + block.width + pad &&
        imgY >= block.y - pad &&
        imgY <= block.y + block.height + pad
      ) {
        const area = block.width * block.height;
        if (!best || area < best.area) {
          best = { block, index, area };
        }
      }
    }
    return best ? { block: best.block, index: best.index } : null;
  };
  return match(0) ?? match(3);
}

/**
 * Hit-test an image coordinate on a screenshot or translated overlay to find
 * the single word under the pointer. When viewing a translated overlay whose
 * text has no clickable words (e.g. Chinese), falls back to the underlying
 * original OCR block text at that location.
 */
export function hitTestPictureWord(
  picture: OcrPicture,
  translation: PictureTranslation | null,
  showOriginal: boolean,
  imgX: number,
  imgY: number,
  sourceTexts?: string[],
): PictureWordHit | null {
  const found = findBlockAt(picture.blocks, imgX, imgY);
  if (!found) return null;
  const { block, index } = found;
  const sourceText = sourceTexts?.[index] ?? block.text;

  if (!showOriginal && translation) {
    const translated = translation.blocks.find((item) => item.id === block.id);
    if (translated?.text && !translated.error) {
      const translatedWord = pickWordInBlock(translated.text, block, imgX, imgY);
      if (translatedWord) {
        return { word: translatedWord, sentence: translated.text, block };
      }
    }
  }

  const sourceWord = pickWordInBlock(sourceText, block, imgX, imgY);
  if (!sourceWord) return null;
  return { word: sourceWord, sentence: sourceText, block };
}