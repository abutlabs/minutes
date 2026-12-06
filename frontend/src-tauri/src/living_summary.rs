//! The living summary: while a meeting records, Claude Code (the user's own
//! `claude` CLI, see `claude_code`) rewrites a short account of the meeting
//! from the live transcript every minute or two: what is being discussed
//! right now, the topics so far, decisions, and what was asked of the user.
//! It is for following a conversation in another language through its live
//! translation, so it reads past the translation's slips.
//!
//! Off unless the user turns it on (the transcript leaves the Mac). Like the
//! live notes, nothing here can fail or delay a recording: `start_session`
//! and `finish_session` return at once, and errors only change its status.
//! Each update is saved as `living-summary.md` in the meeting folder.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::{info, warn};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, EventId, Listener, Runtime};
use tauri_plugin_store::StoreExt;
use tokio_util::sync::CancellationToken;

use crate::audio::transcription_settings::{load_languages, TranscriptLanguages};
use crate::meeting_activity::{self, ActivityStatus};

pub const UPDATE_EVENT: &str = "living-summary-update";
pub const FILE_NAME: &str = "living-summary.md";
const STORE_FILE: &str = "store.json";
const ENABLED_KEY: &str = "livingSummaryEnabled";
const MODEL_KEY: &str = "livingSummaryModel";
const INTERVAL_KEY: &str = "livingSummaryIntervalSeconds";

pub const DEFAULT_INTERVAL_SECONDS: u64 = 90;
const MIN_INTERVAL_SECONDS: u64 = 15;
const MAX_INTERVAL_SECONDS: u64 = 600;
/// Words of transcript before the first summary.
const FIRST_WORDS: usize = 40;
/// New words before a later update is worth a call.
const UPDATE_WORDS: usize = 12;
/// Transcript words sent at most; older text is carried by the previous
/// summary.
const MAX_PROMPT_WORDS: usize = 12_000;
const CALL_TIMEOUT: Duration = Duration::from_secs(150);
const TICK: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub enabled: bool,
    /// `claude --model` alias: "opus" or "sonnet".
    pub model: String,
    pub interval_seconds: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            model: crate::claude_code::DEFAULT_MODEL.to_string(),
            interval_seconds: DEFAULT_INTERVAL_SECONDS,
        }
    }
}

pub fn load_settings<R: Runtime>(app: &AppHandle<R>) -> Settings {
    let defaults = Settings::default();
    let Ok(store) = app.store(STORE_FILE) else {
        return defaults;
    };
    Settings {
        enabled: store
            .get(ENABLED_KEY)
            .and_then(|v| v.as_bool())
            .unwrap_or(defaults.enabled),
        model: store
            .get(MODEL_KEY)
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|m| crate::claude_code::MODELS.contains(&m.as_str()))
            .unwrap_or(defaults.model),
        interval_seconds: store
            .get(INTERVAL_KEY)
            .and_then(|v| v.as_u64())
            .map(clamp_interval)
            .unwrap_or(defaults.interval_seconds),
    }
}

fn clamp_interval(seconds: u64) -> u64 {
    seconds.clamp(MIN_INTERVAL_SECONDS, MAX_INTERVAL_SECONDS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Waiting for enough transcript.
    Waiting,
    Updating,
    Ready,
    /// The last update failed; `markdown` is the one before it.
    Failed,
    /// The meeting ended and its last update is in.
    Finished,
}

/// `living-summary-update` payload and `get_live_living_summary` result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub session_id: String,
    pub meeting_id: Option<String>,
    pub markdown: String,
    /// How far into the meeting the summary reads, in ms.
    pub covered_ms: i64,
    pub status: Status,
    pub error: Option<String>,
    pub model: String,
}

struct ActiveSession {
    session_id: String,
    finish: CancellationToken,
}

static SESSION: Mutex<Option<ActiveSession>> = Mutex::new(None);
static LATEST: Mutex<Option<Snapshot>> = Mutex::new(None);

/// One final transcript line.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    start_ms: i64,
    text: String,
}

#[derive(Deserialize)]
struct TranscriptEvent {
    text: String,
    #[serde(default)]
    is_partial: bool,
    #[serde(default)]
    audio_start_time: f64,
}

fn line_from_event(payload: &str) -> Option<Line> {
    let event: TranscriptEvent = serde_json::from_str(payload).ok()?;
    let text = event.text.trim();
    if event.is_partial || text.is_empty() {
        return None;
    }
    let start = event.audio_start_time;
    Some(Line {
        start_ms: if start.is_finite() && start > 0.0 {
            (start * 1000.0).round() as i64
        } else {
            0
        },
        text: text.to_string(),
    })
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

fn clock(ms: i64) -> String {
    let seconds = ms.max(0) / 1000;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds / 60) % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

/// English names of the languages Canary speaks.
pub fn language_name(code: &str) -> &str {
    match code {
        "bg" => "Bulgarian",
        "cs" => "Czech",
        "da" => "Danish",
        "de" => "German",
        "el" => "Greek",
        "en" => "English",
        "es" => "Spanish",
        "et" => "Estonian",
        "fi" => "Finnish",
        "fr" => "French",
        "hr" => "Croatian",
        "hu" => "Hungarian",
        "it" => "Italian",
        "lt" => "Lithuanian",
        "lv" => "Latvian",
        "mt" => "Maltese",
        "nl" => "Dutch",
        "pl" => "Polish",
        "pt" => "Portuguese",
        "ro" => "Romanian",
        "ru" => "Russian",
        "sk" => "Slovak",
        "sl" => "Slovenian",
        "sv" => "Swedish",
        "uk" => "Ukrainian",
        other => other,
    }
}

/// `languages`: what is spoken and the language the user reads (the
/// summary's); `transcript`: the language of the transcript text.
fn system_prompt(languages: &TranscriptLanguages, transcript: &str) -> String {
    let spoken = language_name(&languages.spoken);
    let written = language_name(&languages.transcript);
    let source = if transcript == languages.spoken && languages.spoken != languages.transcript {
        format!(
            "The people around them speak {spoken}, which the user does not follow well. The transcript below is a live machine transcript in {spoken}."
        )
    } else if languages.spoken == languages.transcript {
        format!(
            "The people around them speak {spoken}. They follow along with a live machine transcript."
        )
    } else {
        format!(
            "The people around them speak {spoken}, which the user follows through a live machine translation into {written}."
        )
    };
    format!(
        "You help someone follow a conversation they are sitting in, in real time. {source} \
The transcript has no speaker names and is full of machine errors: misheard or mistranslated words and names, \
literal translations of idioms, fragments, words repeated in a loop, background talk, and the user's own remarks. \
Work out what is most likely meant from the context and say that; never repeat an obvious error, and mark a real \
doubt with (?). Leave out filler, greetings and noise.

Write a living summary in {written} Markdown. It replaces the previous one each update, and the user glances at it \
between remarks, so keep it short and scannable, in exactly this shape:

## Right now
Two to four sentences: what the conversation is about in the last few minutes, who (by role) seems to want what, \
the tone, and where it is heading. Written so the user could join in.

## So far
One bullet per topic, oldest first: **Topic**: the gist, with the key facts, names, numbers, dates and opinions.

## Decisions and plans
Bullets of what was agreed, planned or promised, and by whom if known. Leave the section out if there are none.

## For you
Questions put to the user, things they may want to answer, ask about or check, as short bullets. Leave the section \
out if there are none.

Stay under 350 words: merge and shorten older topics as the meeting grows, keep the newest detail. Write only the \
summary: no preamble, no closing remark, no code fences."
    )
}

/// The newest transcript lines up to `max_words`, as `[mm:ss] text`, and
/// whether older lines were left out.
fn transcript_text(lines: &[Line], max_words: usize) -> (String, bool) {
    let mut kept = Vec::new();
    let mut words = 0;
    for line in lines.iter().rev() {
        let count = word_count(&line.text);
        if words + count > max_words && !kept.is_empty() {
            break;
        }
        words += count;
        kept.push(format!("[{}] {}", clock(line.start_ms), line.text));
    }
    let omitted = kept.len() < lines.len();
    kept.reverse();
    (kept.join("\n"), omitted)
}

fn user_prompt(previous: &str, lines: &[Line], finished: bool) -> String {
    let (transcript, omitted) = transcript_text(lines, MAX_PROMPT_WORDS);
    let latest = lines.last().map_or(0, |line| line.start_ms);
    let mut prompt = String::new();
    if !previous.trim().is_empty() {
        prompt.push_str(
            "Your previous summary (update it; keep what still holds, so it reads steadily):\n\n",
        );
        prompt.push_str(previous.trim());
        prompt.push_str("\n\n");
    }
    prompt.push_str(if omitted {
        "The transcript so far, minutes from the start (the oldest part is left out; your previous summary covers it):\n\n"
    } else {
        "The transcript so far, minutes from the start:\n\n"
    });
    prompt.push_str(&transcript);
    prompt.push_str(&format!(
        "\n\nThe last line is at {}.{}",
        clock(latest),
        if finished {
            " The meeting has ended: under \"Right now\", say how it ended instead."
        } else {
            ""
        }
    ));
    prompt
}

/// Strip a code fence the model wrapped the summary in anyway.
fn clean_markdown(answer: &str) -> String {
    let trimmed = answer.trim();
    let unfenced = trimmed
        .strip_prefix("```markdown")
        .or_else(|| trimmed.strip_prefix("```md"))
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.trim_end().strip_suffix("```"))
        .unwrap_or(trimmed);
    unfenced.trim().to_string()
}

/// When the next call is due.
fn due(
    total_words: usize,
    new_words: usize,
    have_summary: bool,
    since_last: Option<Duration>,
    interval: Duration,
) -> bool {
    if !have_summary {
        return total_words >= FIRST_WORDS
            && since_last.is_none_or(|elapsed| elapsed >= interval / 2);
    }
    new_words >= UPDATE_WORDS && since_last.is_none_or(|elapsed| elapsed >= interval)
}

fn publish<R: Runtime>(app: &AppHandle<R>, snapshot: &Snapshot) {
    let active = SESSION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.session_id.clone());
    if active.is_some_and(|active| active != snapshot.session_id) {
        return;
    }
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(snapshot.clone());
    if let Err(error) = app.emit(UPDATE_EVENT, snapshot) {
        warn!("Living summary: could not emit an update: {error}");
    }
}

fn meeting_id_of(session_id: &str) -> Option<String> {
    meeting_activity::recording_identity()
        .filter(|r| r.session_id == session_id)
        .and_then(|r| r.meeting_id)
        .or_else(|| meeting_activity::task_meeting_id(session_id))
}

fn is_paused(session_id: &str) -> bool {
    meeting_activity::recording_identity()
        .is_some_and(|r| r.session_id == session_id && r.status == ActivityStatus::Paused)
}

fn save(folder: &Path, markdown: &str) {
    if let Err(error) = std::fs::write(folder.join(FILE_NAME), format!("{markdown}\n")) {
        warn!(
            "Living summary: could not save it in {}: {error}",
            folder.display()
        );
    }
}

async fn current_folder() -> Option<PathBuf> {
    crate::audio::recording_commands::get_meeting_folder_path()
        .await
        .ok()
        .flatten()
        .map(PathBuf::from)
}

/// Start the living summary for a recording session if it is turned on.
/// Infallible and immediate.
pub fn start_session<R: Runtime>(app: &AppHandle<R>, session_id: String) {
    let settings = load_settings(app);
    if let Some(previous) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take() {
        previous.finish.cancel();
    }
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if !settings.enabled {
        return;
    }
    let languages = load_languages(app);
    let transcript_language = crate::live_translation::recognition_languages(app).transcript;
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let listener: EventId = app.listen("transcript-update", move |event: tauri::Event| {
        if let Some(line) = line_from_event(event.payload()) {
            let _ = sender.send(line);
        }
    });
    let finish = CancellationToken::new();
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveSession {
        session_id: session_id.clone(),
        finish: finish.clone(),
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        info!(
            "Living summary started for {session_id} (Claude Code {}, every {} s, {})",
            settings.model,
            settings.interval_seconds,
            languages.label()
        );
        run(
            &app,
            &session_id,
            settings,
            languages,
            transcript_language,
            receiver,
            finish,
        )
        .await;
        app.unlisten(listener);
        let mut active = SESSION.lock().unwrap_or_else(|e| e.into_inner());
        if active.as_ref().is_some_and(|s| s.session_id == session_id) {
            *active = None;
        }
    });
}

async fn run<R: Runtime>(
    app: &AppHandle<R>,
    session_id: &str,
    settings: Settings,
    languages: TranscriptLanguages,
    transcript_language: String,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<Line>,
    finish: CancellationToken,
) {
    let system = system_prompt(&languages, &transcript_language);
    let interval = Duration::from_secs(settings.interval_seconds);
    let mut lines: Vec<Line> = Vec::new();
    let mut total_words = 0;
    let mut new_words = 0;
    let mut last_call: Option<Instant> = None;
    let mut folder: Option<PathBuf> = None;
    let mut snapshot = Snapshot {
        session_id: session_id.to_string(),
        meeting_id: None,
        markdown: String::new(),
        covered_ms: 0,
        status: Status::Waiting,
        error: None,
        model: settings.model.clone(),
    };
    publish(app, &snapshot);

    loop {
        let finished = tokio::select! {
            _ = finish.cancelled() => true,
            _ = tokio::time::sleep(TICK) => false,
        };
        while let Ok(line) = receiver.try_recv() {
            let words = word_count(&line.text);
            total_words += words;
            new_words += words;
            lines.push(line);
        }
        if folder.is_none() {
            folder = current_folder().await;
        }
        if snapshot.meeting_id.is_none() {
            snapshot.meeting_id = meeting_id_of(session_id);
        }
        let have_summary = !snapshot.markdown.is_empty();
        let call = if finished {
            new_words > 0 && total_words >= 10
        } else {
            !is_paused(session_id)
                && due(
                    total_words,
                    new_words,
                    have_summary,
                    last_call.map(|at| at.elapsed()),
                    interval,
                )
        };
        if call {
            let prompt = user_prompt(&snapshot.markdown, &lines, finished);
            let covered_ms = lines.last().map_or(0, |line| line.start_ms);
            let counted = new_words;
            snapshot.status = Status::Updating;
            publish(app, &snapshot);
            last_call = Some(Instant::now());
            // The final call is not cancelled by the stop; the worker is
            // bounded by its timeout.
            let cancel = (!finished).then_some(&finish);
            match crate::claude_code::ask(&settings.model, &system, &prompt, CALL_TIMEOUT, cancel)
                .await
            {
                Ok(answer) => {
                    new_words -= counted.min(new_words);
                    snapshot.markdown = clean_markdown(&answer);
                    snapshot.covered_ms = covered_ms;
                    snapshot.status = Status::Ready;
                    snapshot.error = None;
                    if let Some(folder) = &folder {
                        save(folder, &snapshot.markdown);
                    }
                }
                Err(error) if error.to_string() == "cancelled" => {
                    // Stopped mid-call: the final call below redoes it.
                    snapshot.status = if have_summary {
                        Status::Ready
                    } else {
                        Status::Waiting
                    };
                    if !finished {
                        continue;
                    }
                }
                Err(error) => {
                    warn!("Living summary update failed: {error:#}");
                    snapshot.status = Status::Failed;
                    snapshot.error = Some(error.to_string());
                }
            }
            publish(app, &snapshot);
        }
        if finished {
            break;
        }
    }
    if snapshot.status != Status::Failed {
        snapshot.status = Status::Finished;
    }
    if snapshot.meeting_id.is_none() {
        snapshot.meeting_id = meeting_id_of(session_id);
    }
    publish(app, &snapshot);
    info!(
        "Living summary finished for {session_id}: {} words of summary",
        word_count(&snapshot.markdown)
    );
}

/// Tell the session's worker the recording stopped: it writes its last
/// update in the background.
pub fn finish_session(session_id: &str) {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if session.session_id == session_id {
            session.finish.cancel();
        }
    }
}

// ---- Tauri commands ----

#[derive(Debug, Clone, Serialize)]
pub struct SettingsView {
    #[serde(flatten)]
    pub settings: Settings,
    /// Where the `claude` CLI is, if installed.
    pub cli_path: Option<String>,
    pub models: Vec<String>,
}

#[tauri::command]
pub async fn get_living_summary_settings<R: Runtime>(
    app: AppHandle<R>,
) -> Result<SettingsView, String> {
    let settings = load_settings(&app);
    let cli_path = tokio::task::spawn_blocking(crate::claude_code::find_cli)
        .await
        .ok()
        .flatten()
        .map(|p| p.display().to_string());
    Ok(SettingsView {
        settings,
        cli_path,
        models: crate::claude_code::MODELS
            .iter()
            .map(|m| m.to_string())
            .collect(),
    })
}

#[tauri::command]
pub async fn set_living_summary_settings<R: Runtime>(
    app: AppHandle<R>,
    enabled: bool,
    model: String,
    interval_seconds: u64,
) -> Result<SettingsView, String> {
    if !crate::claude_code::MODELS.contains(&model.as_str()) {
        return Err(format!("Unknown model {model}"));
    }
    let store = app.store(STORE_FILE).map_err(|e| e.to_string())?;
    store.set(ENABLED_KEY, serde_json::json!(enabled));
    store.set(MODEL_KEY, serde_json::json!(model));
    store.set(
        INTERVAL_KEY,
        serde_json::json!(clamp_interval(interval_seconds)),
    );
    store.save().map_err(|e| e.to_string())?;
    get_living_summary_settings(app).await
}

/// A short call to check Claude Code is installed and signed in.
#[tauri::command]
pub async fn test_claude_code(model: String) -> Result<String, String> {
    crate::claude_code::ask(
        &model,
        "Reply with exactly: OK",
        "Say OK.",
        Duration::from_secs(60),
        None,
    )
    .await
    .map_err(|e| e.to_string())
}

/// The living summary of the recording under way (or the last one).
#[tauri::command]
pub fn get_live_living_summary() -> Option<Snapshot> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A meeting's saved living summary, if it has one.
#[tauri::command]
pub async fn get_meeting_living_summary<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
) -> Result<Option<String>, String> {
    use tauri::Manager;
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return Ok(None);
    };
    let pool = state.db_manager.pool().clone();
    let folder: Option<String> =
        sqlx::query_scalar::<_, Option<String>>("SELECT folder_path FROM meetings WHERE id = ?")
            .bind(&meeting_id)
            .fetch_optional(&pool)
            .await
            .map_err(|e| e.to_string())?
            .flatten();
    let Some(folder) = folder.filter(|f| !f.trim().is_empty()) else {
        return Ok(None);
    };
    match std::fs::read_to_string(Path::new(&folder).join(FILE_NAME)) {
        Ok(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_string())),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(seconds: i64, text: &str) -> Line {
        Line {
            start_ms: seconds * 1000,
            text: text.to_string(),
        }
    }

    #[test]
    fn final_transcript_events_become_lines() {
        let line = line_from_event(
            r#"{"text":" Hello there ","is_partial":false,"audio_start_time":61.5,"source":"mic"}"#,
        )
        .unwrap();
        assert_eq!(
            line,
            Line {
                start_ms: 61_500,
                text: "Hello there".into()
            }
        );
        assert!(line_from_event(r#"{"text":"Hel","is_partial":true}"#).is_none());
        assert!(line_from_event(r#"{"text":"  "}"#).is_none());
    }

    #[test]
    fn the_prompt_carries_the_previous_summary_and_timed_lines() {
        let lines = [
            line(5, "We moved in six weeks ago."),
            line(65, "Gas got expensive."),
        ];
        let prompt = user_prompt("## Right now\nMoving.", &lines, false);
        assert!(prompt.starts_with("Your previous summary"));
        assert!(prompt.contains("[00:05] We moved in six weeks ago.\n[01:05] Gas got expensive."));
        assert!(prompt.ends_with("The last line is at 01:05."));
        let last = user_prompt("", &lines, true);
        assert!(!last.contains("previous summary"));
        assert!(last.contains("The meeting has ended"));
    }

    #[test]
    fn a_long_transcript_keeps_its_newest_lines() {
        let lines: Vec<Line> = (0..10).map(|i| line(i, "one two three")).collect();
        let (text, omitted) = transcript_text(&lines, 9);
        assert!(omitted);
        assert_eq!(text.lines().count(), 3);
        assert!(text.starts_with("[00:07]"));
        let (all, omitted) = transcript_text(&lines, 1000);
        assert!(!omitted);
        assert_eq!(all.lines().count(), 10);
    }

    #[test]
    fn updates_wait_for_words_and_the_interval() {
        let minute = Duration::from_secs(60);
        assert!(!due(10, 10, false, None, minute));
        assert!(due(40, 40, false, None, minute));
        assert!(
            !due(500, 10, true, Some(minute * 2), minute),
            "too few new words"
        );
        assert!(!due(500, 100, true, Some(minute / 2), minute), "too soon");
        assert!(due(500, 100, true, Some(minute), minute));
    }

    #[test]
    fn the_system_prompt_names_the_languages() {
        let nl_en = TranscriptLanguages::new("nl", "en").unwrap();
        let translated = system_prompt(&nl_en, "en");
        assert!(translated.contains("speak Dutch"));
        assert!(translated.contains("translation into English"));
        assert!(translated.contains("in English Markdown"));
        let dutch_text = system_prompt(&nl_en, "nl");
        assert!(dutch_text.contains("live machine transcript in Dutch"));
        assert!(dutch_text.contains("in English Markdown"));
        let same = system_prompt(&TranscriptLanguages::english(), "en");
        assert!(same.contains("speak English. They follow along with a live machine transcript."));
    }

    #[test]
    fn code_fences_are_removed() {
        assert_eq!(
            clean_markdown("```markdown\n## Right now\nX\n```"),
            "## Right now\nX"
        );
        assert_eq!(clean_markdown("  ## So far\n- a "), "## So far\n- a");
    }

    #[test]
    fn intervals_are_clamped() {
        assert_eq!(clamp_interval(5), MIN_INTERVAL_SECONDS);
        assert_eq!(clamp_interval(90), 90);
        assert_eq!(clamp_interval(99_999), MAX_INTERVAL_SECONDS);
    }
}
