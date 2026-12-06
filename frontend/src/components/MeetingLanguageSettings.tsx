'use client';

import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Label } from '@/components/ui/label';
import { SegmentedControl } from '@/components/ui/segmented-control';
import { translationsApi, type TranslationEngine } from '@/lib/translations';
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
  speechModelsApi,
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

/** "Dutch → English", or "Dutch" when transcribed as spoken. */
export function languagePairLabel(languages: TranscriptLanguages): string {
  return languages.spoken === languages.transcript
    ? languageName(languages.spoken)
    : `${languageName(languages.spoken)} → ${languageName(languages.transcript)}`;
}

/** The choices of the quick picker: English, then for each other language its
 * translation into English and its own transcript. */
export function quickLanguageChoices(current: TranscriptLanguages | null): TranscriptLanguages[] {
  const choices: TranscriptLanguages[] = [{ spoken: 'en', transcript: 'en' }];
  for (const { code } of MEETING_LANGUAGES) {
    if (code === 'en') continue;
    choices.push({ spoken: code, transcript: 'en' }, { spoken: code, transcript: code });
  }
  if (current && !choices.some((choice) => pairKey(choice) === pairKey(current))) choices.push(current);
  return choices;
}

function pairKey(languages: TranscriptLanguages): string {
  return `${languages.spoken}>${languages.transcript}`;
}

/**
 * The meeting languages next to "New meeting": one select of language pairs.
 * Choosing another language starts the translation model's download when it
 * is missing.
 */
export function MeetingLanguageQuickPicker({ disabled = false }: { disabled?: boolean }) {
  const [languages, setLanguages] = useState<TranscriptLanguages | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let disposed = false;
    const load = () =>
      transcriptLanguagesApi
        .get()
        .then((loaded) => {
          if (!disposed) setLanguages(loaded);
        })
        .catch((error) => console.error('Failed to load the meeting languages:', error));
    void load();
    // Settings may change them too.
    window.addEventListener('focus', load);
    return () => {
      disposed = true;
      window.removeEventListener('focus', load);
    };
  }, []);

  const choose = useCallback(async (key: string) => {
    const [spoken, transcript] = key.split('>');
    const previous = languages;
    setLanguages({ spoken, transcript });
    setSaving(true);
    try {
      const saved = await transcriptLanguagesApi.set({ spoken, transcript });
      setLanguages(saved);
      if (!(saved.spoken === 'en' && saved.transcript === 'en')) {
        const status = await speechModelsApi.status();
        if (status.translation && !status.translation.downloaded && !status.translation.downloading) {
          toast.info('Downloading the translation model', {
            description: 'Meetings in this language get live text once it finishes.',
          });
          speechModelsApi.download(['translation']).catch((error) => {
            toast.error('Could not download the translation model', {
              description: error instanceof Error ? error.message : String(error),
            });
          });
        }
      }
    } catch (error) {
      setLanguages(previous);
      toast.error('Could not change the meeting language', {
        description: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setSaving(false);
    }
  }, [languages]);

  return (
    <div className="mt-2">
      <Select
        value={languages ? pairKey(languages) : undefined}
        disabled={!languages || saving || disabled}
        onValueChange={(value) => void choose(value)}
      >
        <SelectTrigger
          aria-label="Meeting language"
          title="What people speak → the transcript's language"
          className="h-8 text-xs focus:ring-2 focus:ring-focus"
        >
          <SelectValue placeholder="Language" />
        </SelectTrigger>
        <SelectContent>
          {quickLanguageChoices(languages).map((choice) => (
            <SelectItem key={pairKey(choice)} value={pairKey(choice)}>
              {languagePairLabel(choice)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </div>
  );
}

const TRANSLATORS: { value: TranslationEngine; label: string }[] = [
  { value: 'claude-code', label: 'Claude Code (better)' },
  { value: 'canary', label: 'Canary (on this Mac)' },
];

/**
 * Who translates when the transcript language differs from the meeting's: Canary straight from
 * speech, on this Mac, or Claude Code from Canary's transcript in the language spoken, which is
 * far more accurate but sends the transcript text to Anthropic.
 */
export function TranslationEngineSetting({ languages }: { languages: TranscriptLanguages | null }) {
  const [engine, setEngine] = useState<TranslationEngine | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let disposed = false;
    translationsApi
      .getEngine()
      .then((loaded) => {
        if (!disposed) setEngine(loaded);
      })
      .catch((error) => console.warn('Could not load the translation engine:', error));
    return () => {
      disposed = true;
    };
  }, []);

  if (!languages || languages.spoken === languages.transcript || !engine) return null;

  const choose = async (next: TranslationEngine) => {
    const previous = engine;
    setEngine(next);
    setSaving(true);
    try {
      setEngine(await translationsApi.setEngine(next));
    } catch (error) {
      setEngine(previous);
      toast.error('Could not change the translator', {
        description: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="mx-1 space-y-2">
      <div className="flex flex-wrap items-center gap-3">
        <span className="text-sm font-medium text-ink">Translate with</span>
        <SegmentedControl
          aria-label="Translate with"
          value={engine}
          onValueChange={(value) => void choose(value)}
          options={TRANSLATORS}
          disabled={saving}
        />
      </div>
      <p className="text-xs text-ink-muted">
        {engine === 'claude-code'
          ? `Canary writes down the ${languageName(languages.spoken)} as it is spoken, and Claude translates each line a few seconds later, then the whole meeting again once it ends. The transcript text goes to Anthropic, through your Claude Code sign-in. Without Claude Code installed, Canary translates.`
          : `Canary translates straight from speech, on this Mac. Quicker and private, but much less accurate.`}
      </p>
    </div>
  );
}
