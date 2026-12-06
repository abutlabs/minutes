'use client';

import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { ChevronDown, ChevronRight, Loader2, Sparkles } from 'lucide-react';
import {
  LIVING_SUMMARY_UPDATE_EVENT,
  livingSummaryApi,
  livingSummaryStatusText,
  type LivingSummarySnapshot,
} from '@/lib/livingSummary';
import { toneText } from '@/lib/theme-classes';

const MARKDOWN =
  'text-sm leading-6 text-ink [&_h2]:mb-1 [&_h2]:mt-4 [&_h2]:text-xs [&_h2]:font-semibold [&_h2]:uppercase [&_h2]:tracking-wide [&_h2]:text-ink-muted first:[&_h2]:mt-0 [&_li]:my-0.5 [&_p]:my-1 [&_ul]:list-disc [&_ul]:pl-5 [&_strong]:font-semibold';

function SummaryFrame({
  status,
  busy,
  failed,
  markdown,
}: {
  status: string;
  busy: boolean;
  failed: boolean;
  markdown: string;
}) {
  const [open, setOpen] = useState(true);
  return (
    <section aria-label="Living summary" className="mx-8 mb-3 rounded-lg border border-hairline bg-surface-1">
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className="flex w-full items-center gap-2 px-4 py-2 text-left focus-visible:ring-2 focus-visible:ring-focus"
      >
        {open ? <ChevronDown className="h-3.5 w-3.5 text-ink-subtle" /> : <ChevronRight className="h-3.5 w-3.5 text-ink-subtle" />}
        <Sparkles className="h-3.5 w-3.5 text-ink-muted" />
        <span className="text-xs font-semibold text-ink">Living summary</span>
        <span className={`min-w-0 truncate text-xs ${failed ? toneText.warning : 'text-ink-subtle'}`}>{status}</span>
        {busy && <Loader2 className="ml-auto h-3.5 w-3.5 shrink-0 animate-spin text-ink-subtle" />}
      </button>
      {open && markdown && (
        <div className={`max-h-[45vh] overflow-y-auto border-t border-hairline px-4 py-3 ${MARKDOWN}`}>
          <ReactMarkdown remarkPlugins={[remarkGfm]}>{markdown}</ReactMarkdown>
        </div>
      )}
    </section>
  );
}

/** The living summary of the recording under way; nothing when it is turned off. */
export function LiveLivingSummary() {
  const [snapshot, setSnapshot] = useState<LivingSummarySnapshot | null>(null);

  useEffect(() => {
    let disposed = false;
    livingSummaryApi
      .getLive()
      .then((latest) => {
        if (!disposed && latest) setSnapshot((current) => current ?? latest);
      })
      .catch((error) => console.warn('Could not load the living summary:', error));
    const unlisten = listen<LivingSummarySnapshot>(LIVING_SUMMARY_UPDATE_EVENT, (event) => {
      if (!disposed) setSnapshot(event.payload);
    });
    return () => {
      disposed = true;
      void unlisten.then((stop) => stop());
    };
  }, []);

  if (!snapshot) return null;
  return (
    <SummaryFrame
      status={livingSummaryStatusText(snapshot)}
      busy={snapshot.status === 'updating'}
      failed={snapshot.status === 'failed'}
      markdown={snapshot.markdown}
    />
  );
}

/** A finished meeting's saved living summary; nothing when it has none. */
export function MeetingLivingSummary({ meetingId }: { meetingId: string }) {
  const [markdown, setMarkdown] = useState<string | null>(null);

  useEffect(() => {
    let disposed = false;
    setMarkdown(null);
    const load = () =>
      livingSummaryApi
        .getForMeeting(meetingId)
        .then((text) => {
          if (!disposed) setMarkdown(text);
        })
        .catch((error) => console.warn('Could not load the living summary:', error));
    void load();
    // The last update lands just after the meeting is saved.
    const unlisten = listen<LivingSummarySnapshot>(LIVING_SUMMARY_UPDATE_EVENT, (event) => {
      if (event.payload.meeting_id === meetingId && event.payload.status === 'finished') void load();
    });
    return () => {
      disposed = true;
      void unlisten.then((stop) => stop());
    };
  }, [meetingId]);

  if (!markdown) return null;
  return <SummaryFrame status="Written by Claude during the meeting" busy={false} failed={false} markdown={markdown} />;
}
