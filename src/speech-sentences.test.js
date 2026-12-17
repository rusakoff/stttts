import assert from 'node:assert/strict';
import test from 'node:test';
import { SpeechSentences } from './speech-sentences.js';

test('emits complete sentences across chunks and flushes the final fragment', () => {
  const speech = new SpeechSentences();
  assert.deepEqual(speech.push('Версия 2.'), []);
  assert.deepEqual(speech.push('5 готова. Следующая'), ['Версия 2.5 готова.']);
  assert.deepEqual(speech.push(' фраза'), []);
  assert.deepEqual(speech.push('', true), ['Следующая фраза']);
});

test('speaks one placeholder for a fenced code block spread across chunks', () => {
  const speech = new SpeechSentences();
  assert.deepEqual(speech.push('Перед кодом. ``'), []);
  assert.deepEqual(speech.push('`js\nprivate.'), ['Перед кодом.']);
  assert.deepEqual(speech.push('symbols();```\nПосле кода.'), ['Фрагмент кода в чате.']);
  assert.deepEqual(speech.push('', true), ['После кода.']);
});
