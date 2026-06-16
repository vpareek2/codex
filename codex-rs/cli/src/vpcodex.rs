use std::ffi::OsStr;
use std::fs;
use std::fs::OpenOptions;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use codex_config::CONFIG_TOML_FILE;
use codex_config::HookHandlerConfig;
use codex_config::MatcherGroup;
use codex_config::TomlValue;
use codex_config::version_for_toml;
use codex_core::config::find_codex_home;
use codex_hooks::hook_event_key_label;
use codex_hooks::hook_key;
use codex_protocol::protocol::HookEventName;
use serde::Serialize;
use serde_json::Value;

const TRACE_SCHEMA_VERSION: &str = "vpcodex.raw_event.v1";

#[derive(Clone)]
struct HookSpec {
    event_name: HookEventName,
    matcher: Option<&'static str>,
    timeout_sec: u64,
    status_message: &'static str,
}

#[derive(Serialize)]
struct NormalizedHookIdentity {
    event_name: &'static str,
    #[serde(flatten)]
    group: MatcherGroup,
}

pub(crate) fn is_vpcodex_process() -> bool {
    std::env::args_os()
        .next()
        .as_deref()
        .and_then(|argv0| Path::new(argv0).file_stem())
        .is_some_and(|stem| stem == "vpcodex")
}

pub(crate) fn bootstrap() -> anyhow::Result<()> {
    let codex_home = find_codex_home()?;
    fs::create_dir_all(codex_home.as_path())
        .with_context(|| format!("failed to create vpcodex home {}", codex_home.display()))?;
    create_trace_dirs(codex_home.as_path())?;

    let exe = std::env::current_exe().context("failed to resolve current vpcodex executable")?;
    let command = format!("{} trace-hook", shell_quote(exe.as_os_str()));
    let hooks_path = codex_home.join("hooks.json");
    write_hooks_json(hooks_path.as_path(), &command)?;
    trust_hooks(codex_home.as_path(), hooks_path.as_path(), &command)?;
    Ok(())
}

pub(crate) fn run_trace_hook() -> anyhow::Result<()> {
    if let Err(err) = run_trace_hook_inner() {
        let _ = log_trace_hook_error(&format!("{err:#}"));
    }
    Ok(())
}

fn run_trace_hook_inner() -> anyhow::Result<()> {
    let codex_home = find_codex_home()?;
    fs::create_dir_all(codex_home.as_path())?;
    create_trace_dirs(codex_home.as_path())?;

    let mut stdin = String::new();
    std::io::stdin()
        .read_to_string(&mut stdin)
        .context("failed to read hook stdin")?;
    let parsed_payload = serde_json::from_str::<Value>(&stdin);
    let mut payload = match parsed_payload {
        Ok(value) => value,
        Err(err) => serde_json::json!({
            "hook_event_name": "MalformedHookPayload",
            "raw_stdin": stdin,
            "parse_error": err.to_string(),
        }),
    };

    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let repo = repo_metadata(&cwd);
    let now = now_utc();
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let hook_event_name = payload
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();

    let sidecars = if hook_event_name == "Stop" {
        capture_stop_sidecars(
            codex_home.as_path(),
            &now.date,
            &repo,
            &session_id,
            &payload,
        )
        .unwrap_or_else(|err| serde_json::json!({ "error": err.to_string() }))
    } else {
        Value::Null
    };

    if let Some(object) = payload.as_object_mut() {
        object.insert("_vpcodex_sidecars".to_string(), sidecars.clone());
    }

    let event = serde_json::json!({
        "schema_version": TRACE_SCHEMA_VERSION,
        "event_id": format!("{}-{}", now.unix_millis, std::process::id()),
        "timestamp": now.iso8601,
        "repo": {
            "name": repo.name,
            "root": repo.root.as_ref().map(|path| path.display().to_string()),
            "branch": repo.branch,
            "commit": repo.commit,
            "dirty": repo.dirty,
        },
        "codex": {
            "session_id": session_id,
            "turn_id": payload.get("turn_id").and_then(Value::as_str),
            "hook_event_name": hook_event_name,
            "model": payload.get("model").and_then(Value::as_str),
            "permission_mode": payload.get("permission_mode").and_then(Value::as_str),
            "transcript_path": payload.get("transcript_path").and_then(Value::as_str),
            "agent_id": payload.get("agent_id").and_then(Value::as_str),
            "agent_type": payload.get("agent_type").and_then(Value::as_str),
        },
        "payload": payload,
        "sidecars": sidecars,
    });

    let raw_path = codex_home
        .join("traces")
        .join("raw")
        .join(&now.date)
        .join(safe_path_component(&repo.name))
        .join(format!("{}.jsonl", safe_path_component(&session_id)));
    append_jsonl(&raw_path, &event)?;
    Ok(())
}

fn hook_specs() -> Vec<HookSpec> {
    vec![
        HookSpec {
            event_name: HookEventName::SessionStart,
            matcher: Some("*"),
            timeout_sec: 10,
            status_message: "Recording vpcodex session start",
        },
        HookSpec {
            event_name: HookEventName::UserPromptSubmit,
            matcher: None,
            timeout_sec: 10,
            status_message: "Recording vpcodex prompt",
        },
        HookSpec {
            event_name: HookEventName::PreToolUse,
            matcher: Some("*"),
            timeout_sec: 10,
            status_message: "Recording vpcodex tool call",
        },
        HookSpec {
            event_name: HookEventName::PermissionRequest,
            matcher: Some("*"),
            timeout_sec: 10,
            status_message: "Recording vpcodex permission request",
        },
        HookSpec {
            event_name: HookEventName::PostToolUse,
            matcher: Some("*"),
            timeout_sec: 10,
            status_message: "Recording vpcodex tool result",
        },
        HookSpec {
            event_name: HookEventName::SubagentStart,
            matcher: Some("*"),
            timeout_sec: 10,
            status_message: "Recording vpcodex subagent start",
        },
        HookSpec {
            event_name: HookEventName::SubagentStop,
            matcher: Some("*"),
            timeout_sec: 30,
            status_message: "Recording vpcodex subagent stop",
        },
        HookSpec {
            event_name: HookEventName::Stop,
            matcher: None,
            timeout_sec: 120,
            status_message: "Recording vpcodex stop",
        },
    ]
}

fn write_hooks_json(path: &Path, command: &str) -> anyhow::Result<()> {
    let mut hooks = serde_json::Map::new();
    for spec in hook_specs() {
        let mut group = serde_json::json!({
            "hooks": [{
                "type": "command",
                "command": command,
                "timeout": spec.timeout_sec,
                "statusMessage": spec.status_message,
            }],
        });
        if let Some(matcher) = spec.matcher
            && let Some(object) = group.as_object_mut()
        {
            object.insert("matcher".to_string(), Value::String(matcher.to_string()));
        }
        hooks.insert(
            hook_event_name(spec.event_name).to_string(),
            Value::Array(vec![group]),
        );
    }

    let contents = serde_json::to_vec_pretty(&serde_json::json!({ "hooks": hooks }))?;
    fs::write(path, contents).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

fn trust_hooks(codex_home: &Path, hooks_path: &Path, command: &str) -> anyhow::Result<()> {
    let config_path = codex_home.join(CONFIG_TOML_FILE);
    let mut root = if config_path.exists() {
        let contents = fs::read_to_string(&config_path)
            .with_context(|| format!("failed to read {}", config_path.display()))?;
        toml::from_str::<toml::Value>(&contents)
            .with_context(|| format!("failed to parse {}", config_path.display()))?
            .as_table()
            .cloned()
            .unwrap_or_default()
    } else {
        toml::value::Table::new()
    };

    if let Some(hooks) = root.get_mut("hooks").and_then(toml::Value::as_table_mut) {
        hooks.remove("state");
    }
    if root
        .get("hooks")
        .and_then(toml::Value::as_table)
        .is_some_and(toml::value::Table::is_empty)
    {
        root.remove("hooks");
    }

    let key_source = hooks_path.display().to_string();
    let mut state = Vec::new();
    for spec in hook_specs() {
        let key = hook_key(
            &key_source,
            spec.event_name,
            /*group_index*/ 0,
            /*handler_index*/ 0,
        );
        let trusted_hash = command_hook_hash(&spec, command)?;
        state.push((key, trusted_hash));
    }

    let contents = toml::to_string_pretty(&toml::Value::Table(root))?;
    let contents = append_hook_state_toml(contents, &state);
    fs::write(&config_path, contents)
        .with_context(|| format!("failed to write {}", config_path.display()))?;
    Ok(())
}

fn append_hook_state_toml(mut contents: String, state: &[(String, String)]) -> String {
    if !contents.is_empty() && !contents.ends_with('\n') {
        contents.push('\n');
    }
    if !contents.is_empty() {
        contents.push('\n');
    }
    contents.push_str("[hooks.state]\n");
    for (key, trusted_hash) in state {
        contents.push_str(&toml_quote_string(key));
        contents.push_str(" = { trusted_hash = ");
        contents.push_str(&toml_quote_string(trusted_hash));
        contents.push_str(" }\n");
    }
    contents
}

fn toml_quote_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn command_hook_hash(spec: &HookSpec, command: &str) -> anyhow::Result<String> {
    let group = MatcherGroup {
        matcher: spec.matcher.map(ToOwned::to_owned),
        hooks: vec![HookHandlerConfig::Command {
            command: command.to_string(),
            command_windows: None,
            timeout_sec: Some(spec.timeout_sec),
            r#async: false,
            status_message: Some(spec.status_message.to_string()),
        }],
    };
    let identity = NormalizedHookIdentity {
        event_name: hook_event_key_label(spec.event_name),
        group,
    };
    let value = TomlValue::try_from(identity)?;
    Ok(version_for_toml(&value))
}

fn create_trace_dirs(codex_home: &Path) -> anyhow::Result<()> {
    for dir in ["raw", "episodes", "snapshots", "transcripts", "logs"] {
        fs::create_dir_all(codex_home.join("traces").join(dir))?;
    }
    Ok(())
}

#[derive(Default)]
struct RepoMetadata {
    name: String,
    root: Option<PathBuf>,
    branch: Option<String>,
    commit: Option<String>,
    dirty: Option<bool>,
}

fn repo_metadata(cwd: &Path) -> RepoMetadata {
    let root = git_stdout(cwd, &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
    let base = root.as_deref().unwrap_or(cwd);
    let name = base
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("unknown")
        .to_string();
    let branch = git_stdout(cwd, &["branch", "--show-current"]);
    let commit = git_stdout(cwd, &["rev-parse", "HEAD"]);
    let dirty = git_stdout(cwd, &["status", "--porcelain=v1"]).map(|status| !status.is_empty());

    RepoMetadata {
        name,
        root,
        branch,
        commit,
        dirty,
    }
}

fn capture_stop_sidecars(
    codex_home: &Path,
    date: &str,
    repo: &RepoMetadata,
    session_id: &str,
    payload: &Value,
) -> anyhow::Result<Value> {
    let repo_name = safe_path_component(&repo.name);
    let session_name = safe_path_component(session_id);
    let snapshot_dir = codex_home
        .join("traces")
        .join("snapshots")
        .join(date)
        .join(&repo_name)
        .join(&session_name);
    fs::create_dir_all(&snapshot_dir)?;

    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| repo.root.clone().unwrap_or_else(|| PathBuf::from(".")));

    write_command_output(
        &snapshot_dir.join("git-status.txt"),
        &cwd,
        &["status", "--porcelain=v1"],
    )?;
    write_command_output(
        &snapshot_dir.join("git-head.txt"),
        &cwd,
        &["rev-parse", "HEAD"],
    )?;
    write_command_output(
        &snapshot_dir.join("git-diff-stat.txt"),
        &cwd,
        &["diff", "--stat"],
    )?;
    write_command_output(
        &snapshot_dir.join("git-diff.patch"),
        &cwd,
        &["diff", "--binary"],
    )?;
    write_command_output(
        &snapshot_dir.join("git-diff-cached.patch"),
        &cwd,
        &["diff", "--cached", "--binary"],
    )?;

    let transcript_copy = payload
        .get("transcript_path")
        .and_then(Value::as_str)
        .and_then(|path| copy_transcript(codex_home, date, &repo_name, &session_name, path).ok());

    Ok(serde_json::json!({
        "snapshot_dir": snapshot_dir.display().to_string(),
        "transcript_copy": transcript_copy.map(|path| path.display().to_string()),
    }))
}

fn write_command_output(path: &Path, cwd: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = Command::new("git").args(args).current_dir(cwd).output();
    match output {
        Ok(output) => {
            let mut data = output.stdout;
            if !output.stderr.is_empty() {
                data.extend_from_slice(b"\n--- stderr ---\n");
                data.extend_from_slice(&output.stderr);
            }
            fs::write(path, data)?;
        }
        Err(err) => fs::write(
            path,
            format!("failed to run git {}: {err}\n", args.join(" ")),
        )?,
    }
    Ok(())
}

fn copy_transcript(
    codex_home: &Path,
    date: &str,
    repo_name: &str,
    session_name: &str,
    transcript_path: &str,
) -> anyhow::Result<PathBuf> {
    let source = PathBuf::from(transcript_path);
    let target_dir = codex_home
        .join("traces")
        .join("transcripts")
        .join(date)
        .join(repo_name);
    fs::create_dir_all(&target_dir)?;
    let target = target_dir.join(format!("{session_name}.jsonl"));
    fs::copy(source, &target)?;
    Ok(target)
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn append_jsonl(path: &Path, value: &Value) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, value)?;
    writeln!(file)?;
    Ok(())
}

fn log_trace_hook_error(message: &str) -> anyhow::Result<()> {
    let codex_home = find_codex_home()?;
    let path = codex_home
        .join("traces")
        .join("logs")
        .join("trace-hook.log");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{} {message}", now_utc().iso8601)?;
    Ok(())
}

struct UtcNow {
    unix_millis: u128,
    iso8601: String,
    date: String,
}

fn now_utc() -> UtcNow {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let unix_secs = duration.as_secs() as i64;
    let millis = duration.subsec_millis();
    let days = unix_secs.div_euclid(86_400);
    let seconds_of_day = unix_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    let date = format!("{year:04}-{month:02}-{day:02}");
    UtcNow {
        unix_millis: duration.as_millis(),
        iso8601: format!("{date}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z"),
        date,
    }
}

fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y as i32, m as u32, d as u32)
}

fn safe_path_component(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '-' | '_' => ch,
            _ => '_',
        })
        .collect::<String>();
    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

fn shell_quote(value: &OsStr) -> String {
    let value = value.to_string_lossy();
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn hook_event_name(event_name: HookEventName) -> &'static str {
    match event_name {
        HookEventName::PreToolUse => "PreToolUse",
        HookEventName::PermissionRequest => "PermissionRequest",
        HookEventName::PostToolUse => "PostToolUse",
        HookEventName::PreCompact => "PreCompact",
        HookEventName::PostCompact => "PostCompact",
        HookEventName::SessionStart => "SessionStart",
        HookEventName::UserPromptSubmit => "UserPromptSubmit",
        HookEventName::SubagentStart => "SubagentStart",
        HookEventName::SubagentStop => "SubagentStop",
        HookEventName::Stop => "Stop",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_path_component_replaces_path_separators() {
        assert_eq!(safe_path_component("a/b:c"), "a_b_c");
    }

    #[test]
    fn civil_from_days_formats_unix_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }
}
