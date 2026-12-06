import { invoke } from '@tauri-apps/api/core';

/** Transcript translations by Claude Code: live per line, then the whole meeting after it. */
export const LIVE_TRANSLATION_EVENT = 'transcript-translation';
export const MEETING_TRANSLATION_EVENT = 'meeting-translation-updated';

export type TranslationEngine = 'canary' | 'claude-code';

export interface LiveTranslation {
  session_id: string;
  sequence_id: number;
  start: number;
  text: string;
}

export interface TranslatedLine {
  /** Transcript row id, or `seq-<n>` for a live line. */
  key: string;
  start: number;
  source: string;
  text: string;
}

export interface MeetingTranslations {
  from: string;
  to: string;
  pass: 'live' | 'meeting';
  model: string;
  lines: TranslatedLine[];
}

export const translationsApi = {
  getEngine: () => invoke<TranslationEngine>('get_translation_engine'),
  setEngine: (engine: TranslationEngine) => invoke<TranslationEngine>('set_translation_engine', { engine }),
  getLive: () => invoke<LiveTranslation[]>('get_live_translations'),
  getForMeeting: (meetingId: string) => invoke<MeetingTranslations | null>('get_meeting_translations', { meetingId }),
  translateMeeting: (meetingId: string) => invoke<number>('translate_meeting_transcript', { meetingId }),
};

const startKey = (seconds: number) => Math.round(seconds * 10);

/**
 * Each segment's translation, by segment id: the line saved under its id, else the line that
 * starts at the same moment with the same text (live lines are saved by sequence, not row id).
 */
export function translationsBySegment(
  translations: MeetingTranslations | null,
  segments: { id: string; timestamp: number; text: string }[],
): Map<string, string> {
  const result = new Map<string, string>();
  if (!translations) return result;
  const byKey = new Map(translations.lines.map((line) => [line.key, line.text]));
  const byStart = new Map<number, TranslatedLine[]>();
  for (const line of translations.lines) {
    const key = startKey(line.start);
    byStart.set(key, [...(byStart.get(key) ?? []), line]);
  }
  for (const segment of segments) {
    const keyed = byKey.get(segment.id);
    if (keyed) {
      result.set(segment.id, keyed);
      continue;
    }
    const candidates = byStart.get(startKey(segment.timestamp)) ?? [];
    const match = candidates.find((line) => line.source.trim() === segment.text.trim()) ?? candidates[0];
    if (match) result.set(segment.id, match.text);
  }
  return result;
}

/** Live translations by segment id, matched on the transcript's sequence id. */
export function liveTranslationsBySegment(
  translations: LiveTranslation[],
  transcripts: { id: string; sequence_id?: number }[],
): Map<string, string> {
  const bySequence = new Map(translations.map((line) => [line.sequence_id, line.text]));
  const result = new Map<string, string>();
  for (const transcript of transcripts) {
    if (transcript.sequence_id === undefined) continue;
    const text = bySequence.get(transcript.sequence_id);
    if (text) result.set(transcript.id, text);
  }
  return result;
}
