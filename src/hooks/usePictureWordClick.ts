import { useCallback, useEffect, useRef, useState } from 'react';
import { useAppStore } from '../store/useAppStore';
import { clientPointToImagePoint, hitTestPictureWord, type PictureWordHit } from '../utils/pictureWordHit';
import type { OcrPicture, PictureTranslation } from '../types';

const DRAG_THRESHOLD_PX = 5;
const ZOOMED_CLICK_DELAY_MS = 220;

interface Options {
  canvasRef: React.RefObject<HTMLCanvasElement | null>;
  picture: OcrPicture | null | undefined;
  translation: PictureTranslation | null;
  showOriginal: boolean;
  isZoomed: boolean;
  isZoomDragging: boolean;
  sourceTexts?: string[];
}

export function usePictureWordClick({
  canvasRef,
  picture,
  translation,
  showOriginal,
  isZoomed,
  isZoomDragging,
  sourceTexts,
}: Options) {
  const [hoveredWord, setHoveredWord] = useState<string | null>(null);
  const downPointRef = useRef<{ x: number; y: number } | null>(null);
  const movedRef = useRef(false);
  const clickTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const cancelPendingClick = useCallback(() => {
    if (clickTimerRef.current !== null) {
      clearTimeout(clickTimerRef.current);
      clickTimerRef.current = null;
    }
  }, []);

  useEffect(() => cancelPendingClick, [cancelPendingClick]);

  const hitAt = useCallback(
    (clientX: number, clientY: number): PictureWordHit | null => {
      const canvas = canvasRef.current;
      if (!canvas || !picture || !picture.blocks.length) return null;
      const rect = canvas.getBoundingClientRect();
      const point = clientPointToImagePoint(clientX, clientY, rect, picture.width, picture.height);
      if (!point) return null;
      return hitTestPictureWord(picture, translation, showOriginal, point.x, point.y, sourceTexts);
    },
    [canvasRef, picture, translation, showOriginal, sourceTexts],
  );

  const onMouseDown = useCallback((e: React.MouseEvent<HTMLElement>) => {
    if (e.button !== 0) return;
    downPointRef.current = { x: e.clientX, y: e.clientY };
    movedRef.current = false;
  }, []);

  const onMouseMove = useCallback(
    (e: React.MouseEvent<HTMLElement>) => {
      const down = downPointRef.current;
      if (down && Math.hypot(e.clientX - down.x, e.clientY - down.y) > DRAG_THRESHOLD_PX) {
        movedRef.current = true;
      }
      if (isZoomDragging) {
        setHoveredWord(null);
        return;
      }
      const hit = hitAt(e.clientX, e.clientY);
      setHoveredWord(hit ? hit.word : null);
    },
    [hitAt, isZoomDragging],
  );

  const onMouseUp = useCallback(() => {
    downPointRef.current = null;
  }, []);

  const onMouseLeave = useCallback(() => {
    downPointRef.current = null;
    setHoveredWord(null);
  }, []);

  const onClick = useCallback(
    (e: React.MouseEvent<HTMLElement>) => {
      if (e.button !== 0 || movedRef.current) {
        movedRef.current = false;
        return;
      }
      const hit = hitAt(e.clientX, e.clientY);
      if (!hit) return;

      e.stopPropagation();
      cancelPendingClick();

      const lookup = () => {
        void useAppStore.getState().pushLookup(hit.word, { text: hit.sentence, word: hit.word });
      };

      if (isZoomed) {
        clickTimerRef.current = setTimeout(() => {
          clickTimerRef.current = null;
          lookup();
        }, ZOOMED_CLICK_DELAY_MS);
      } else {
        lookup();
      }
    },
    [hitAt, isZoomed, cancelPendingClick],
  );

  return {
    hoveredWord,
    onMouseDown,
    onMouseMove,
    onMouseUp,
    onMouseLeave,
    onClick,
    cancelPendingClick,
  };
}