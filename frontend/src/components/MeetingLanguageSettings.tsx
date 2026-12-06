'use client';

import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Label } from '@/components/ui/label';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import {
  MEETING_LANGUAGES,
  languageName,
  transcriptLanguageOptions,
  transcriptLanguagesApi,
  withSpokenLanguage,
  type TranscriptLanguages,
} from '@/lib/speechModels';

/**
 * What people speak in meetings and what language the transcript is written
 * in. English/English uses the English models; anything else uses Canary,
 * live and after the meeting. Takes effect at the next recording.
 */
export function MeetingLanguageSettings({ onChange }: { onChange?: (languages: TranscriptLanguages) => void }) {
  const [languages, setLanguages] = useState<TranscriptLanguages | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    transcriptLanguagesApi
      .get()
      .then((loaded) => {
        setLanguages(loaded);
        onChange?.(loaded);
      })
      .catch((error) => console.error('Failed to load the meeting languages:', error));
    // onChange is a callback from the parent; load once.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const save = useCallback(
    async (next: TranscriptLanguages) => {
      const previous = languages;
      setLanguages(next);
      onChange?.(next);
      setSaving(true);
      try {
        const saved = await transcriptLanguagesApi.set(next);
        setLanguages(saved);
        onChange?.(saved);
      } catch (error) {
        setLanguages(previous);
        if (previous) onChange?.(previous);
        toast.error('Could not save the meeting languages', {
          description: error instanceof Error ? error.message : String(error),
        });
      } finally {
        setSaving(false);
      }
    },
    [languages, onChange],
  );

  const spoken = languages?.spoken ?? 'en';
  const transcript = languages?.transcript ?? 'en';

  return (
    <div className="grid gap-4 sm:grid-cols-2">
      <div>
        <Label className="mb-1 block text-sm font-medium text-ink">Meeting language</Label>
        <p className="mx-1 mb-2 text-xs text-ink-muted">What people speak. Other languages are not transcribed reliably.</p>
        <div className="mx-1">
          <Select
            value={spoken}
            disabled={!languages || saving}
            onValueChange={(value) => languages && void save(withSpokenLanguage(languages, value))}
          >
            <SelectTrigger aria-label="Meeting language" className="focus:ring-2 focus:ring-focus">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {MEETING_LANGUAGES.map((language) => (
                <SelectItem key={language.code} value={language.code}>
                  {language.name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      </div>
      <div>
        <Label className="mb-1 block text-sm font-medium text-ink">Transcript language</Label>
        <p className="mx-1 mb-2 text-xs text-ink-muted">
          {spoken === transcript ? 'Transcribed as spoken.' : `Translated from ${languageName(spoken)}.`}
        </p>
        <div className="mx-1">
          <Select
            value={transcript}
            disabled={!languages || saving}
            onValueChange={(value) => languages && void save({ spoken, transcript: value })}
          >
            <SelectTrigger aria-label="Transcript language" className="focus:ring-2 focus:ring-focus">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {transcriptLanguageOptions(spoken).map((code) => (
                <SelectItem key={code} value={code}>
                  {languageName(code)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      </div>
    </div>
  );
}
