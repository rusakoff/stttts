const segmenter = typeof Intl.Segmenter === 'function'
  ? new Intl.Segmenter('ru', { granularity: 'sentence' })
  : null;

function spokenText(text) {
  return text
    .replace(/!?\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/https?:\/\/[^\s),;!?]+[^\s.,);!?]/g, 'ссылка')
    .replace(/^[\t ]{0,3}(?:[#>*-]+|\d+\.)[\t ]+/gm, '')
    .replace(/[*_`~|]/g, '')
    .replace(/\s+/g, ' ').trim();
}

function splitSentences(text) {
  if (segmenter) return Array.from(segmenter.segment(text), item => item.segment);
  return text.match(/[^]+?(?:[.!?…]+[»”"')\]]*\s+|$)/g) ?? [];
}

export class SpeechSentences {
  pending = '';
  fenceTail = '';
  inFence = false;

  push(delta, final = false) {
    const parts = (this.fenceTail + delta).split('```');
    const tail = parts.at(-1);
    // Keep an incomplete fence until the next chunk supplies its remaining backticks.
    this.fenceTail = final ? '' : tail.match(/`{1,2}$/)?.[0] ?? '';
    if (this.fenceTail) parts[parts.length - 1] = tail.slice(0, -this.fenceTail.length);
    for (const [index, part] of parts.entries()) {
      if (index !== 0) {
        this.inFence = !this.inFence;
        if (this.inFence) this.pending += ' Фрагмент кода в чате. ';
      }
      if (!this.inFence) this.pending += part;
    }

    const sentences = splitSentences(this.pending);
    // The final segment can still be extended by the next delta.
    this.pending = final ? '' : sentences.pop() ?? '';
    const words = [];
    // A very long sentence still needs bounded synthesis requests.
    for (const sentence of sentences) {
      const normalized = spokenText(sentence);
      for (const piece of normalized.match(/.{1,360}(?:\s|$)|.{1,360}/gu) ?? []) {
        if (/[\p{L}\p{N}]/u.test(piece)) words.push(piece.trim());
      }
    }
    return words;
  }
}
