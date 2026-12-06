import { expect, test } from 'bun:test';
import { livingSummaryStatusText, meetingClock, type LivingSummarySnapshot } from './livingSummary';

const snapshot = (patch: Partial<LivingSummarySnapshot>): LivingSummarySnapshot => ({
  session_id: 's',
  meeting_id: null,
  markdown: '',
  covered_ms: 0,
  status: 'waiting',
  error: null,
  model: 'opus',
  ...patch,
});

test('meeting clock', () => {
  expect(meetingClock(0)).toBe('00:00');
  expect(meetingClock(65_400)).toBe('01:05');
  expect(meetingClock(3_725_000)).toBe('1:02:05');
});

test('status lines', () => {
  expect(livingSummaryStatusText(null)).toBe('');
  expect(livingSummaryStatusText(snapshot({ status: 'updating' }))).toBe('Writing the first summary…');
  expect(livingSummaryStatusText(snapshot({ status: 'updating', markdown: 'x', covered_ms: 90_000 }))).toContain('01:30');
  expect(livingSummaryStatusText(snapshot({ status: 'ready', covered_ms: 120_000 }))).toBe('Up to 02:00');
  expect(livingSummaryStatusText(snapshot({ status: 'failed', error: 'Not logged in' }))).toContain('Not logged in');
});
