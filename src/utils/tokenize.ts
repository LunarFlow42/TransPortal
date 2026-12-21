export interface SentenceToken {
  text: string;
  /** Latin/ASCII word that can be looked up in the dictionary. */
  isWord: boolean;
}

const WORD_RE = /^[\p{Script=Latin}0-9]+(?:['’-][\p{Script=Latin}0-9]+)*$/u;
const SPLIT_RE = /([\p{Script=Latin}0-9]+(?:['’-][\p{Script=Latin}0-9]+)*|\s+|[^\s\p{Script=Latin}0-9]+)/gu;

/** Normalize a clicked token into a clean dictionary lookup word. */
export function normalizeLookupWord(raw: string): string {
  return raw
    .replace(/’/g, "'")
    .replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, '')
    .trim();
}

/**
 * Split a sentence into look-up-able words, punctuation, symbols, and whitespace.
 *
 * CJK text is not word-segmented and stays in non-word runs so translated
 * Chinese is never rendered as noisy clickable tokens. Every character
 * (including underscores and symbols) is preserved verbatim.
 */
export function tokenizeSentence(sentence: string): SentenceToken[] {
  if (!sentence) return [];
  const parts = sentence.match(SPLIT_RE) ?? [sentence];
  return parts.map((text) => ({ text, isWord: WORD_RE.test(text) }));
}