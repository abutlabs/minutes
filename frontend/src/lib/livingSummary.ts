import { invoke } from '@tauri-apps/api/core';

/** The living summary: Claude Code (the user's own `claude` CLI) summarising the live transcript. */
export const LIVING_SUMMARY_UPDATE_EVENT = 'living-summary-update';

export type ClaudeCodeModel = 'opus' | 'sonnet';

export interface LivingSummarySettings {
  enabled: boolean;
  model: ClaudeCodeModel;
  interval_seconds: number;
  /** Where the `claude` CLI is; null when it is not installed. */
  cli_path: string | null;
  models: ClaudeCodeModel[];
}

export type LivingSummaryStatus = 'waiting' | 'updating' | 'ready' | 'failed' | 'finished';

export interface LivingSummarySnapshot {
  session_id: string;
  meeting_id: string | null;
  markdown: string;
  /** How far into the meeting the summary reads, in ms. */
  covered_ms: number;
  status: LivingSummaryStatus;
  error: string | null;
  model: string;
}

export const LIVING_SUMMARY_INTERVALS = [
  { seconds: 20, label: 'Every 20 seconds' },
  { seconds: 30, label: 'Every 30 seconds' },
  { seconds: 45, label: 'Every 45 seconds' },
  { seconds: 60, label: 'Every minute' },
  { seconds: 90, label: 'Every 1½ minutes' },
  { seconds: 120, label: 'Every 2 minutes' },
  { seconds: 300, label: 'Every 5 minutes' },
] as const;

export const livingSummaryApi = {
  getSettings: () => invoke<LivingSummarySettings>('get_living_summary_settings'),
  setSettings: (settings: Pick<LivingSummarySettings, 'enabled' | 'model' | 'interval_seconds'>) =>
    invoke<LivingSummarySettings>('set_living_summary_settings', {
      enabled: settings.enabled,
      model: settings.model,
      intervalSeconds: settings.interval_seconds,
    }),
  test: (model: ClaudeCodeModel) => invoke<string>('test_claude_code', { model }),
  getLive: () => invoke<LivingSummarySnapshot | null>('get_live_living_summary'),
  getForMeeting: (meetingId: string) => invoke<string | null>('get_meeting_living_summary', { meetingId }),
};

/** "12:34" from ms into the meeting. */
export function meetingClock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const mmss = `${String(minutes).padStart(2, '0')}:${String(seconds).padStart(2, '0')}`;
  return hours > 0 ? `${hours}:${mmss}` : mmss;
}

/** The line under the living summary's heading. */
export function livingSummaryStatusText(snapshot: LivingSummarySnapshot | null): string {
  if (!snapshot) return '';
  switch (snapshot.status) {
    case 'waiting':
      return 'Waiting for the conversation to get going…';
    case 'updating':
      return snapshot.markdown ? `Updating… (last read up to ${meetingClock(snapshot.covered_ms)})` : 'Writing the first summary…';
    case 'ready':
      return `Up to ${meetingClock(snapshot.covered_ms)}`;
    case 'failed':
      return `Update failed: ${snapshot.error ?? 'unknown error'}`;
    case 'finished':
      return 'Meeting ended';
  }
}
