import { expect, test } from 'bun:test';
import { liveTranslationsBySegment, translationsBySegment, type MeetingTranslations } from './translations';

const file = (lines: MeetingTranslations['lines']): MeetingTranslations => ({ from: 'nl', to: 'en', pass: 'meeting', model: 'opus', lines });

test('saved translations match by row id, then by start time and text', () => {
  const translations = file([
    { key: 'row-1', start: 1.0, source: 'Ja.', text: 'Yes.' },
    { key: 'seq-4', start: 12.52, source: 'Hoe gaan we het vertellen?', text: 'How do we tell them?' },
  ]);
  const map = translationsBySegment(translations, [
    { id: 'row-1', timestamp: 1.0, text: 'Ja.' },
    { id: 'row-2', timestamp: 12.5, text: 'Hoe gaan we het vertellen?' },
    { id: 'row-3', timestamp: 30, text: 'Nee.' },
  ]);
  expect(map.get('row-1')).toBe('Yes.');
  expect(map.get('row-2')).toBe('How do we tell them?');
  expect(map.has('row-3')).toBe(false);
  expect(translationsBySegment(null, [{ id: 'a', timestamp: 0, text: 'x' }]).size).toBe(0);
});

test('live translations match by sequence id', () => {
  const map = liveTranslationsBySegment(
    [{ session_id: 's', sequence_id: 7, start: 3, text: 'At my parents’.' }],
    [{ id: 'a', sequence_id: 7 }, { id: 'b', sequence_id: 8 }, { id: 'c' }],
  );
  expect(map.get('a')).toBe('At my parents’.');
  expect(map.size).toBe(1);
});
