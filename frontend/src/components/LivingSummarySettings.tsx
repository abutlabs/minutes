'use client';

import { useEffect, useState } from 'react';
import { CheckCircle2, Loader2 } from 'lucide-react';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { SegmentedControl } from '@/components/ui/segmented-control';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import {
  LIVING_SUMMARY_INTERVALS,
  livingSummaryApi,
  type ClaudeCodeModel,
  type LivingSummarySettings as Settings,
} from '@/lib/livingSummary';
import { panel } from '@/lib/theme-classes';

const MODELS: { value: ClaudeCodeModel; label: string }[] = [
  { value: 'opus', label: 'Opus (best)' },
  { value: 'sonnet', label: 'Sonnet (faster)' },
];

/**
 * Settings → Summary → Living summary: Claude Code (the user's own `claude` CLI, on their
 * subscription) rewrites a short summary of the meeting from the live transcript every minute
 * or two. Off by default, since the transcript leaves the Mac.
 */
export function LivingSummarySettings() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [tested, setTested] = useState(false);

  useEffect(() => {
    let disposed = false;
    livingSummaryApi
      .getSettings()
      .then((loaded) => {
        if (!disposed) setSettings(loaded);
      })
      .catch((error) => console.warn('Could not load the living summary settings:', error));
    return () => {
      disposed = true;
    };
  }, []);

  const save = async (patch: Partial<Pick<Settings, 'enabled' | 'model' | 'interval_seconds'>>) => {
    if (!settings) return;
    const previous = settings;
    const next = { ...settings, ...patch };
    setSettings(next);
    setSaving(true);
    try {
      setSettings(await livingSummaryApi.setSettings(next));
    } catch (error) {
      setSettings(previous);
      toast.error('Could not save the living summary settings', {
        description: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setSaving(false);
    }
  };

  const test = async () => {
    if (!settings) return;
    setTesting(true);
    setTested(false);
    try {
      await livingSummaryApi.test(settings.model);
      setTested(true);
    } catch (error) {
      toast.error('Claude Code did not answer', {
        description: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setTesting(false);
    }
  };

  const installed = Boolean(settings?.cli_path);

  return (
    <div className="rounded-lg border border-hairline bg-surface-raised p-6 shadow-sm">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h3 className="mb-2 text-lg font-semibold text-ink">Living summary with Claude Code</h3>
          <p id="living-summary-description" className="text-sm text-ink-muted">
            While you record, Claude rewrites a short summary as often as every 20 seconds: what is being discussed right
            now, the topics so far, decisions, and what was asked of you. It reads past translation mistakes,
            so it is the easiest way to follow a meeting in another language. It runs on your own Claude Code
            sign-in and subscription, with no API key.
          </p>
        </div>
        <Switch
          aria-label="Living summary with Claude Code"
          aria-describedby="living-summary-description"
          checked={settings?.enabled ?? false}
          disabled={!settings || saving || (!installed && !settings.enabled)}
          onCheckedChange={(enabled) => void save({ enabled })}
        />
      </div>

      {settings && !installed && (
        <p className={`mt-4 rounded-md px-3 py-2 text-xs ${panel.warning}`}>
          Claude Code is not installed: the <code>claude</code> command was not found. Install it and sign in, then
          reopen this page.
        </p>
      )}

      {settings?.enabled && (
        <p className={`mt-4 rounded-md px-3 py-2 text-xs ${panel.info}`}>
          The meeting&apos;s transcript is sent to Anthropic for each update, so it leaves this Mac. Let the people in
          the room know. Each update uses your Claude plan&apos;s usage.
        </p>
      )}

      {settings && installed && (
        <div className="mt-4 flex flex-wrap items-center gap-3">
          <SegmentedControl
            aria-label="Claude model"
            value={settings.model}
            onValueChange={(model) => void save({ model })}
            options={MODELS}
            disabled={saving}
          />
          <Select
            value={String(settings.interval_seconds)}
            disabled={saving}
            onValueChange={(value) => void save({ interval_seconds: Number(value) })}
          >
            <SelectTrigger aria-label="How often it updates" className="h-9 w-48 text-sm focus:ring-2 focus:ring-focus">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {LIVING_SUMMARY_INTERVALS.map((interval) => (
                <SelectItem key={interval.seconds} value={String(interval.seconds)}>
                  {interval.label}
                </SelectItem>
              ))}
              {!LIVING_SUMMARY_INTERVALS.some((interval) => interval.seconds === settings.interval_seconds) && (
                <SelectItem value={String(settings.interval_seconds)}>Every {settings.interval_seconds} s</SelectItem>
              )}
            </SelectContent>
          </Select>
          <Button variant="outline" size="sm" onClick={() => void test()} disabled={testing}>
            {testing ? <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" /> : tested ? <CheckCircle2 className="mr-1.5 h-3.5 w-3.5" /> : null}
            {tested ? 'Claude Code works' : 'Test Claude Code'}
          </Button>
        </div>
      )}
    </div>
  );
}
