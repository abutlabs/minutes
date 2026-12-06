//! Translation through Claude Code: the meeting is transcribed in the language
//! spoken (Canary's strong case), and Claude translates the transcript.
//!
//! - Live, each finished line goes to a fast model (Haiku) with the lines
//!   before it as context, a couple of seconds behind the speech.
//! - After the meeting, once the final pass has re-transcribed the whole
//!   recording, a stronger model (Opus) translates the final transcript in
//!   large chunks, with the meeting so far as context.
//!
//! Translations are kept beside the transcript in `translations.json` in the
//! meeting folder, by transcript row id (or `seq-<n>` for live lines) and start
//! time. Off unless the user chooses Claude Code for translation (the
//! transcript text leaves the Mac); without the CLI, Canary translates as
//! before.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, EventId, Listener, Manager, Runtime};
use tauri_plugin_store::StoreExt;
use tokio_util::sync::CancellationToken;

use crate::audio::transcription_settings::{load_languages, TranscriptLanguages};

pub const LIVE_EVENT: &str = "transcript-translation";
pub const MEETING_EVENT: &str = "meeting-translation-updated";
pub const FILE_NAME: &str = "translations.json";
const STORE_FILE: &str = "store.json";
pub const ENGINE_KEY: &str = "translationEngine";
pub const ENGINE_CANARY: &str = "canary";
pub const ENGINE_CLAUDE: &str = "claude-code";

const LIVE_MODEL: &str = "haiku";
const MEETING_MODEL: &str = "opus";
/// Lines translated together live when they pile up.
const LIVE_BATCH: usize = 6;
/// Earlier lines (with their translations) sent as context.
const CONTEXT_LINES: usize = 8;
/// Lines per call after the meeting.
const MEETING_CHUNK: usize = 60;
const LIVE_TIMEOUT: Duration = Duration::from_secs(45);
const MEETING_TIMEOUT: Duration = Duration::from_secs(240);

pub fn load_engine<R: Runtime>(app: &AppHandle<R>) -> String {
    app.store(STORE_FILE)
        .ok()
        .and_then(|store| store.get(ENGINE_KEY))
        .and_then(|value| value.as_str().map(str::to_string))
        .filter(|engine| engine == ENGINE_CLAUDE)
        .unwrap_or_else(|| ENGINE_CANARY.to_string())
}

/// The target language when Claude Code translates this setup: the user chose
/// it, the languages differ, and the CLI is installed.
fn claude_target(engine: &str, languages: &TranscriptLanguages, cli_found: bool) -> Option<String> {
    (engine == ENGINE_CLAUDE && languages.spoken != languages.transcript && cli_found)
        .then(|| languages.transcript.clone())
}

/// Where Claude Code translates, the language to translate into.
pub fn claude_translation<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let languages = load_languages(app);
    if languages.spoken == languages.transcript || load_engine(app) != ENGINE_CLAUDE {
        return None;
    }
    claude_target(
        ENGINE_CLAUDE,
        &languages,
        crate::claude_code::find_cli().is_some(),
    )
}

/// The languages the speech model runs in: the spoken language as itself
/// when Claude Code translates, the user's pair otherwise.
pub fn recognition_languages<R: Runtime>(app: &AppHandle<R>) -> TranscriptLanguages {
    let languages = load_languages(app);
    if claude_translation(app).is_some() {
        TranscriptLanguages {
            transcript: languages.spoken.clone(),
            spoken: languages.spoken,
        }
    } else {
        languages
    }
}

// ---- The translations file ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslatedLine {
    /// Transcript row id, or `seq-<n>` for a live line.
    pub key: String,
    /// Seconds from the start of the recording.
    pub start: f64,
    pub source: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Translations {
    /// Language of `source`.
    pub from: String,
    /// Language of `text`.
    pub to: String,
    /// "live" (Haiku during the meeting) or "meeting" (Opus after it).
    pub pass: String,
    pub model: String,
    pub lines: Vec<TranslatedLine>,
}

fn read_file(folder: &Path) -> Option<Translations> {
    let raw = std::fs::read_to_string(folder.join(FILE_NAME)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_file(folder: &Path, translations: &Translations) {
    let path = folder.join(FILE_NAME);
    let tmp = folder.join(format!("{FILE_NAME}.tmp"));
    let written = serde_json::to_vec_pretty(translations)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| Ok(std::fs::write(&tmp, bytes)?))
        .and_then(|_| Ok(std::fs::rename(&tmp, &path)?));
    if let Err(error) = written {
        warn!("Translations: could not save {}: {error}", path.display());
    }
}

// ---- Prompts ----

fn language_name(code: &str) -> String {
    crate::living_summary::language_name(code).to_string()
}

fn system_prompt(from: &str, to: &str) -> String {
    format!(
        "You translate a conversation from {from} into natural, idiomatic {to}. The {from} comes from speech \
recognition of people talking around a table, so it has errors: misheard words and names, fragments, words \
repeated in a loop. Translate what was most likely said, using the earlier lines as context; keep names; do not \
add explanations. Keep a filler line short (\"Uh.\", \"Yes.\"). Answer with only a JSON array of strings: one \
translation per numbered line, in order, the same count as the lines given.",
        from = language_name(from),
        to = language_name(to),
    )
}

fn user_prompt(context: &[(String, String)], lines: &[String]) -> String {
    let mut prompt = String::new();
    if !context.is_empty() {
        prompt.push_str("Earlier lines, for context only (original → translation):\n");
        for (source, text) in context {
            prompt.push_str(&format!("- {source} → {text}\n"));
        }
        prompt.push('\n');
    }
    prompt.push_str(&format!("Translate these {} line(s):\n", lines.len()));
    for (index, line) in lines.iter().enumerate() {
        prompt.push_str(&format!("{}. {}\n", index + 1, line));
    }
    prompt
}

/// The translations in a reply: a JSON array with one string per line. A
/// single line also takes a plain-text reply.
fn parse_reply(reply: &str, expected: usize) -> Result<Vec<String>> {
    let trimmed = reply.trim();
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.trim_end().strip_suffix("```"))
        .unwrap_or(trimmed)
        .trim();
    let array = unfenced
        .find('[')
        .zip(unfenced.rfind(']'))
        .and_then(|(start, end)| (start < end).then(|| &unfenced[start..=end]));
    if let Some(array) = array {
        if let Ok(texts) = serde_json::from_str::<Vec<String>>(array) {
            if texts.len() == expected {
                return Ok(texts.into_iter().map(|t| t.trim().to_string()).collect());
            }
            bail!("{} translations for {expected} lines", texts.len());
        }
    }
    if expected == 1 && !unfenced.is_empty() && !unfenced.starts_with('[') {
        return Ok(vec![unfenced.trim_matches('"').to_string()]);
    }
    Err(anyhow!("the reply was not a list of translations"))
}

async fn translate(
    model: &str,
    from: &str,
    to: &str,
    context: &[(String, String)],
    lines: &[String],
    timeout: Duration,
) -> Result<Vec<String>> {
    let reply = crate::claude_code::ask(
        model,
        &system_prompt(from, to),
        &user_prompt(context, lines),
        timeout,
        None,
    )
    .await?;
    parse_reply(&reply, lines.len())
}

// ---- Live ----

#[derive(Debug, Clone, Serialize)]
pub struct LiveTranslation {
    pub session_id: String,
    pub sequence_id: u64,
    pub start: f64,
    pub text: String,
}

struct ActiveSession {
    session_id: String,
    finish: CancellationToken,
}

static SESSION: Mutex<Option<ActiveSession>> = Mutex::new(None);
/// The live translations of the current (or last) session, for the panel to
/// rehydrate after navigating.
static LATEST: Mutex<Vec<LiveTranslation>> = Mutex::new(Vec::new());

#[derive(Deserialize)]
struct TranscriptEvent {
    text: String,
    #[serde(default)]
    is_partial: bool,
    #[serde(default)]
    sequence_id: u64,
    #[serde(default)]
    audio_start_time: f64,
}

#[derive(Debug, Clone)]
struct Pending {
    sequence_id: u64,
    start: f64,
    text: String,
}

fn pending_from_event(payload: &str) -> Option<Pending> {
    let event: TranscriptEvent = serde_json::from_str(payload).ok()?;
    let text = event.text.trim();
    (!event.is_partial && !text.is_empty()).then(|| Pending {
        sequence_id: event.sequence_id,
        start: event.audio_start_time,
        text: text.to_string(),
    })
}

/// Start live translation for a recording session when Claude Code
/// translates. Infallible and immediate.
pub fn start_session<R: Runtime>(app: &AppHandle<R>, session_id: String) {
    if let Some(previous) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take() {
        previous.finish.cancel();
    }
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let Some(to) = claude_translation(app) else {
        return;
    };
    let from = load_languages(app).spoken;
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let listener: EventId = app.listen("transcript-update", move |event: tauri::Event| {
        if let Some(line) = pending_from_event(event.payload()) {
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
            "Live translation started for {session_id} ({from}→{to} with Claude Code {LIVE_MODEL})"
        );
        run_live(&app, &session_id, &from, &to, receiver, finish).await;
        app.unlisten(listener);
        let mut active = SESSION.lock().unwrap_or_else(|e| e.into_inner());
        if active.as_ref().is_some_and(|s| s.session_id == session_id) {
            *active = None;
        }
    });
}

async fn current_folder() -> Option<PathBuf> {
    crate::audio::recording_commands::get_meeting_folder_path()
        .await
        .ok()
        .flatten()
        .map(PathBuf::from)
}

async fn run_live<R: Runtime>(
    app: &AppHandle<R>,
    session_id: &str,
    from: &str,
    to: &str,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<Pending>,
    finish: CancellationToken,
) {
    let mut queue: VecDeque<Pending> = VecDeque::new();
    let mut done: Vec<TranslatedLine> = Vec::new();
    let mut folder: Option<PathBuf> = None;
    let mut stopping = false;
    loop {
        if queue.is_empty() {
            if stopping {
                break;
            }
            tokio::select! {
                line = receiver.recv() => match line {
                    Some(line) => queue.push_back(line),
                    None => break,
                },
                _ = finish.cancelled() => {
                    stopping = true;
                }
            }
        }
        while let Ok(line) = receiver.try_recv() {
            queue.push_back(line);
        }
        if queue.is_empty() {
            continue;
        }
        if folder.is_none() {
            folder = current_folder().await;
        }
        let batch: Vec<Pending> = queue.drain(..queue.len().min(LIVE_BATCH)).collect();
        let context: Vec<(String, String)> = done
            .iter()
            .rev()
            .take(CONTEXT_LINES)
            .rev()
            .map(|line| (line.source.clone(), line.text.clone()))
            .collect();
        let sources: Vec<String> = batch.iter().map(|line| line.text.clone()).collect();
        match translate(LIVE_MODEL, from, to, &context, &sources, LIVE_TIMEOUT).await {
            Ok(texts) => {
                for (line, text) in batch.into_iter().zip(texts) {
                    let live = LiveTranslation {
                        session_id: session_id.to_string(),
                        sequence_id: line.sequence_id,
                        start: line.start,
                        text: text.clone(),
                    };
                    LATEST
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(live.clone());
                    if let Err(error) = app.emit(LIVE_EVENT, &live) {
                        warn!("Live translation: could not emit: {error}");
                    }
                    done.push(TranslatedLine {
                        key: format!("seq-{}", line.sequence_id),
                        start: line.start,
                        source: line.text,
                        text,
                    });
                }
                if let Some(folder) = &folder {
                    write_file(
                        folder,
                        &Translations {
                            from: from.to_string(),
                            to: to.to_string(),
                            pass: "live".into(),
                            model: LIVE_MODEL.into(),
                            lines: done.clone(),
                        },
                    );
                }
            }
            Err(error) => {
                // Skip these lines rather than hold up the ones behind them;
                // the pass after the meeting translates everything again.
                warn!(
                    "Live translation of {} line(s) failed: {error:#}",
                    sources.len()
                );
            }
        }
    }
    info!(
        "Live translation finished for {session_id}: {} lines",
        done.len()
    );
}

/// The recording stopped: translate what is queued, then end.
pub fn finish_session(session_id: &str) {
    if let Some(session) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if session.session_id == session_id {
            session.finish.cancel();
        }
    }
}

// ---- After the meeting ----

async fn meeting_folder<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
) -> Result<Option<PathBuf>> {
    let state = app
        .try_state::<crate::state::AppState>()
        .ok_or_else(|| anyhow!("The database is not ready"))?;
    let folder: Option<String> =
        sqlx::query_scalar::<_, Option<String>>("SELECT folder_path FROM meetings WHERE id = ?")
            .bind(meeting_id)
            .fetch_optional(state.db_manager.pool())
            .await?
            .flatten();
    Ok(folder.filter(|f| !f.trim().is_empty()).map(PathBuf::from))
}

/// Translate a meeting's whole transcript with Opus, replacing its live
/// translations. `from`/`to` default to the meeting's file, then the setting.
pub async fn translate_meeting<R: Runtime>(app: &AppHandle<R>, meeting_id: &str) -> Result<usize> {
    let folder = meeting_folder(app, meeting_id)
        .await?
        .ok_or_else(|| anyhow!("The meeting has no folder"))?;
    let existing = read_file(&folder);
    let languages = load_languages(app);
    let from = crate::audio::model_provenance::read_transcription_model(&folder)
        .and_then(|model| model.languages)
        .map(|l| l.transcript)
        .or_else(|| existing.as_ref().map(|t| t.from.clone()))
        .unwrap_or_else(|| languages.spoken.clone());
    let to = existing
        .as_ref()
        .map(|t| t.to.clone())
        .unwrap_or_else(|| languages.transcript.clone());
    if from == to {
        bail!("The transcript is already in {}", language_name(&to));
    }
    let state = app
        .try_state::<crate::state::AppState>()
        .ok_or_else(|| anyhow!("The database is not ready"))?;
    let rows: Vec<(String, String, Option<f64>)> = sqlx::query_as(
        "SELECT id, transcript, audio_start_time FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time ASC",
    )
    .bind(meeting_id)
    .fetch_all(state.db_manager.pool())
    .await?;
    if rows.is_empty() {
        bail!("The meeting has no transcript");
    }
    info!(
        "Translating meeting {meeting_id}: {} lines {from}→{to} with Claude Code {MEETING_MODEL}",
        rows.len()
    );
    let mut lines: Vec<TranslatedLine> = Vec::with_capacity(rows.len());
    for chunk in rows.chunks(MEETING_CHUNK) {
        let context: Vec<(String, String)> = lines
            .iter()
            .rev()
            .take(CONTEXT_LINES * 2)
            .rev()
            .map(|line| (line.source.clone(), line.text.clone()))
            .collect();
        let sources: Vec<String> = chunk
            .iter()
            .map(|(_, text, _)| text.trim().to_string())
            .collect();
        let texts = match translate(
            MEETING_MODEL,
            &from,
            &to,
            &context,
            &sources,
            MEETING_TIMEOUT,
        )
        .await
        {
            Ok(texts) => texts,
            // A long chunk that came back short: retry it in halves.
            Err(error) if chunk.len() > 1 => {
                warn!("Meeting translation chunk failed ({error:#}); retrying in halves");
                let mid = chunk.len() / 2;
                let mut texts = translate(
                    MEETING_MODEL,
                    &from,
                    &to,
                    &context,
                    &sources[..mid],
                    MEETING_TIMEOUT,
                )
                .await?;
                texts.extend(
                    translate(
                        MEETING_MODEL,
                        &from,
                        &to,
                        &context,
                        &sources[mid..],
                        MEETING_TIMEOUT,
                    )
                    .await?,
                );
                texts
            }
            Err(error) => return Err(error),
        };
        for ((id, source, start), text) in chunk.iter().zip(texts) {
            lines.push(TranslatedLine {
                key: id.clone(),
                start: start.unwrap_or(0.0),
                source: source.trim().to_string(),
                text,
            });
        }
    }
    let count = lines.len();
    write_file(
        &folder,
        &Translations {
            from,
            to,
            pass: "meeting".into(),
            model: MEETING_MODEL.into(),
            lines,
        },
    );
    let _ = app.emit(
        MEETING_EVENT,
        serde_json::json!({ "meeting_id": meeting_id }),
    );
    info!("Translated meeting {meeting_id}: {count} lines");
    Ok(count)
}

/// After the final pass replaced a meeting's transcript: if it was translated
/// live, translate the final transcript in the background.
pub fn after_final_pass<R: Runtime>(app: &AppHandle<R>, meeting_id: &str) {
    let app = app.clone();
    let meeting_id = meeting_id.to_string();
    tauri::async_runtime::spawn(async move {
        let Ok(Some(folder)) = meeting_folder(&app, &meeting_id).await else {
            return;
        };
        if read_file(&folder).is_none() {
            return;
        }
        if let Err(error) = translate_meeting(&app, &meeting_id).await {
            warn!("Translating meeting {meeting_id} after its final pass failed: {error:#}");
        }
    });
}

// ---- Tauri commands ----

#[tauri::command]
pub fn get_live_translations() -> Vec<LiveTranslation> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[tauri::command]
pub async fn get_meeting_translations<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
) -> Result<Option<Translations>, String> {
    let folder = meeting_folder(&app, &meeting_id)
        .await
        .map_err(|e| e.to_string())?;
    Ok(folder.and_then(|folder| read_file(&folder)))
}

#[tauri::command]
pub async fn translate_meeting_transcript<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
) -> Result<usize, String> {
    translate_meeting(&app, &meeting_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_translation_engine<R: Runtime>(app: AppHandle<R>) -> String {
    load_engine(&app)
}

#[tauri::command]
pub async fn set_translation_engine<R: Runtime>(
    app: AppHandle<R>,
    engine: String,
) -> Result<String, String> {
    if engine != ENGINE_CANARY && engine != ENGINE_CLAUDE {
        return Err(format!("Unknown translation engine {engine}"));
    }
    let store = app.store(STORE_FILE).map_err(|e| e.to_string())?;
    store.set(ENGINE_KEY, serde_json::json!(engine));
    store.save().map_err(|e| e.to_string())?;
    // The live model runs in other languages now: load it again next time.
    if !crate::audio::recording_commands::is_recording().await {
        crate::audio::live_streaming::engine::unload();
    }
    Ok(engine)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_translates_only_other_languages_with_the_cli() {
        let nl_en = TranscriptLanguages::new("nl", "en").unwrap();
        assert_eq!(
            claude_target(ENGINE_CLAUDE, &nl_en, true),
            Some("en".into())
        );
        assert_eq!(claude_target(ENGINE_CLAUDE, &nl_en, false), None);
        assert_eq!(claude_target(ENGINE_CANARY, &nl_en, true), None);
        let nl_nl = TranscriptLanguages::new("nl", "nl").unwrap();
        assert_eq!(claude_target(ENGINE_CLAUDE, &nl_nl, true), None);
    }

    #[test]
    fn replies_are_json_arrays_of_one_translation_per_line() {
        assert_eq!(
            parse_reply("[\"At my parents'.\", \"How do we tell it?\"]", 2).unwrap(),
            vec!["At my parents'.", "How do we tell it?"]
        );
        assert_eq!(
            parse_reply("```json\n[\"Yes.\"]\n```", 1).unwrap(),
            vec!["Yes."]
        );
        assert!(parse_reply("[\"one\"]", 2).is_err());
        assert_eq!(
            parse_reply("Yes, that's a good one.", 1).unwrap(),
            vec!["Yes, that's a good one."]
        );
        assert!(parse_reply("not json", 2).is_err());
    }

    #[test]
    fn the_prompt_numbers_new_lines_after_the_context() {
        let prompt = user_prompt(
            &[("bij mijn ouders.".into(), "At my parents'.".into())],
            &["Hoe gaan we het vertellen?".into(), "Ja.".into()],
        );
        assert!(prompt.starts_with("Earlier lines"));
        assert!(prompt.contains("- bij mijn ouders. → At my parents'.\n"));
        assert!(
            prompt.ends_with("Translate these 2 line(s):\n1. Hoe gaan we het vertellen?\n2. Ja.\n")
        );
        assert!(system_prompt("nl", "en").contains("from Dutch into natural, idiomatic English"));
    }

    #[test]
    fn final_transcript_events_are_queued_with_their_sequence() {
        let line = pending_from_event(
            r#"{"text":" Ja. ","is_partial":false,"sequence_id":7,"audio_start_time":12.5}"#,
        )
        .unwrap();
        assert_eq!(
            (line.sequence_id, line.start, line.text.as_str()),
            (7, 12.5, "Ja.")
        );
        assert!(pending_from_event(r#"{"text":"J","is_partial":true}"#).is_none());
    }
}
