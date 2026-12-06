//! Claude Code as a model: the user's own `claude` CLI, run headless
//! (`claude -p`) on their subscription, so no API key is needed.
//!
//! Each call is a single answer with every tool, MCP server, skill and
//! setting source turned off, nothing saved as a session, in an empty working
//! folder: the model sees only the prompt it is given and can do nothing but
//! reply. The text sent leaves the Mac (to Anthropic), so callers only use it
//! when the user turned it on.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use log::{info, warn};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

/// The model alias passed to `--model` by default: the latest Opus.
pub const DEFAULT_MODEL: &str = "opus";
/// The models offered in Settings (aliases `claude` resolves to the latest).
pub const MODELS: [&str; 2] = ["opus", "sonnet"];

/// Where the CLI is usually installed. A GUI app does not get the login
/// shell's PATH, so these are checked before asking the shell.
fn candidates(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local/bin/claude"),
        home.join(".claude/local/claude"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
        home.join(".npm-global/bin/claude"),
        home.join(".bun/bin/claude"),
    ]
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The `claude` CLI, if it is installed.
pub fn find_cli() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    if let Some(found) = candidates(&home).into_iter().find(|p| is_executable(p)) {
        return Some(found);
    }
    // Installed somewhere else: ask a login shell.
    let output = std::process::Command::new("/bin/zsh")
        .args(["-lc", "command -v claude"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    (output.status.success() && is_executable(&path)).then_some(path)
}

/// `claude -p --output-format json`'s reply.
#[derive(Debug, Deserialize)]
struct CliResult {
    #[serde(default)]
    is_error: bool,
    #[serde(default)]
    result: String,
    #[serde(default)]
    subtype: String,
}

/// The reply text of a `claude -p --output-format json` run.
fn parse_output(stdout: &str) -> Result<String> {
    // The JSON result is the last line; anything before it is noise.
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| anyhow!("Claude Code gave no answer"))?;
    let parsed: CliResult =
        serde_json::from_str(line).context("Claude Code's answer could not be read")?;
    if parsed.is_error || (parsed.subtype != "success" && !parsed.subtype.is_empty()) {
        let reason = if parsed.result.trim().is_empty() {
            parsed.subtype
        } else {
            parsed.result
        };
        bail!("Claude Code: {}", reason.trim());
    }
    Ok(parsed.result.trim().to_string())
}

/// The arguments of a headless, tool-less call.
fn arguments(model: &str, system_prompt: &str) -> Vec<String> {
    [
        "-p",
        "--model",
        model,
        "--output-format",
        "json",
        "--tools",
        "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--setting-sources",
        "",
        "--system-prompt",
        system_prompt,
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// An empty folder to run in, so the CLI picks up no project files.
fn work_dir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("minutes-claude-code");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Ask Claude Code once: `prompt` on stdin, `system_prompt` as the system
/// prompt. Fails on a timeout, cancellation, a missing or signed-out CLI, or
/// a usage limit, with the CLI's own message.
pub async fn ask(
    model: &str,
    system_prompt: &str,
    prompt: &str,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<String> {
    let cli = find_cli().ok_or_else(|| {
        anyhow!("Claude Code is not installed: the `claude` command was not found")
    })?;
    let started = Instant::now();
    let mut command = tokio::process::Command::new(&cli);
    command
        .args(arguments(model, system_prompt))
        .current_dir(work_dir()?)
        .env(
            "PATH",
            format!(
                "{}:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
                cli.parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            ),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .context("Claude Code could not be started")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let waiting = tokio::time::timeout(timeout, child.wait_with_output());
    let output = match cancel {
        Some(cancel) => tokio::select! {
            output = waiting => output,
            _ = cancel.cancelled() => bail!("cancelled"),
        },
        None => waiting.await,
    }
    .map_err(|_| anyhow!("Claude Code did not answer within {} s", timeout.as_secs()))??;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let answer = parse_output(&stdout).map_err(|error| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        if !output.status.success() && !stderr.is_empty() {
            warn!("Claude Code failed ({}): {stderr}", output.status);
            anyhow!("{error} ({})", stderr.lines().last().unwrap_or(stderr))
        } else {
            error
        }
    })?;
    info!(
        "Claude Code ({model}) answered in {:.1} s ({} chars in, {} out)",
        started.elapsed().as_secs_f32(),
        prompt.len(),
        answer.len()
    );
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_the_json_result() {
        let out = "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"  ## Right now\\nTalk.  \"}\n";
        assert_eq!(parse_output(out).unwrap(), "## Right now\nTalk.");
    }

    #[test]
    fn an_error_result_carries_the_cli_message() {
        let out = "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"Not logged in · Please run /login\"}";
        let error = parse_output(out).unwrap_err().to_string();
        assert!(error.contains("Not logged in"), "{error}");
        assert!(parse_output("").is_err());
        assert!(
            parse_output("{\"subtype\":\"error_max_turns\",\"result\":\"\"}")
                .unwrap_err()
                .to_string()
                .contains("error_max_turns")
        );
    }

    #[test]
    fn calls_have_no_tools_settings_or_sessions() {
        let args = arguments("opus", "Be brief.");
        let joined = args.join(" ");
        assert!(joined.starts_with("-p --model opus --output-format json"));
        let tools = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args[tools + 1], "");
        for flag in [
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--no-session-persistence",
        ] {
            assert!(args.iter().any(|a| a == flag), "{flag}");
        }
        assert_eq!(args.last().unwrap(), "Be brief.");
    }
}
