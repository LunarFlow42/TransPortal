import React, { useMemo } from 'react';
import { useAppStore } from '../store/useAppStore';
import { cn } from '../utils/cn';
import { normalizeLookupWord, tokenizeSentence } from '../utils/tokenize';

interface InteractiveSentenceProps {
  sentence: string;
  currentWord?: string;
  onWordClick?: (word: string) => void;
  className?: string;
  /** Render word tokens in the muted colour (used for the source snippet). */
  muted?: boolean;
  /** Container tag; use `'span'` when nested inside an existing `<p>`. */
  as?: 'p' | 'span' | 'div';
}

export const InteractiveSentence: React.FC<InteractiveSentenceProps> = ({
  sentence,
  currentWord,
  onWordClick,
  className,
  muted = false,
  as = 'p',
}) => {
  const pushLookup = useAppStore((state) => state.pushLookup);

  // Tokenize into clickable words, punctuation, and whitespace. CJK text
  // stays in non-word runs and is rendered verbatim.
  const tokens = useMemo(() => tokenizeSentence(sentence), [sentence]);

  const activateWord = (token: string) => {
    const word = normalizeLookupWord(token);
    if (!word) return;

    if (onWordClick) {
      onWordClick(word);
    } else {
      void pushLookup(word, { text: sentence, word });
    }
  };

  const handleWordClick = (token: string, e: React.MouseEvent) => {
    e.stopPropagation();
    // A non-empty selection means the user is selecting/copying, not tapping.
    if (window.getSelection()?.toString()) return;
    activateWord(token);
  };

  const handleWordKeyDown = (token: string, e: React.KeyboardEvent) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      e.stopPropagation();
      activateWord(token);
    } else if (e.key === ' ') {
      e.preventDefault();
      e.stopPropagation();
    }
  };

  const handleWordKeyUp = (token: string, e: React.KeyboardEvent) => {
    if (e.key === ' ') {
      e.preventDefault();
      e.stopPropagation();
      activateWord(token);
    }
  };

  const Tag = as;

  return (
    <Tag className={cn('select-text text-sm leading-relaxed tracking-normal', className)}>
      {tokens.map((token, index) => {
        if (!token.isWord) {
          // Punctuation / whitespace / CJK runs: keep the inherited colour so
          // translated Chinese is never dimmed.
          return <span key={index}>{token.text}</span>;
        }

        const isCurrent =
          currentWord &&
          normalizeLookupWord(token.text).toLowerCase() === normalizeLookupWord(currentWord).toLowerCase();

        return (
          <span
            key={index}
            role="button"
            tabIndex={0}
            onClick={(e) => handleWordClick(token.text, e)}
            onKeyDown={(e) => handleWordKeyDown(token.text, e)}
            onKeyUp={(e) => handleWordKeyUp(token.text, e)}
            className={cn(
              'cursor-pointer rounded-[2px] transition-colors duration-150 focus-visible:outline-2 focus-visible:outline-[var(--accent-b)] focus-visible:outline-offset-1',
              isCurrent
                ? 'font-semibold text-[var(--accent-b)] underline decoration-[var(--accent-b)]/60 underline-offset-4'
                : muted
                  ? 'hover:text-[var(--accent-b)] hover:underline decoration-[var(--accent-b)]/40 underline-offset-2'
                  : 'hover:text-[var(--accent-b)] hover:underline decoration-[var(--accent-b)]/40 underline-offset-2 active:opacity-80',
            )}
          >
            {token.text}
          </span>
        );
      })}
    </Tag>
  );
};