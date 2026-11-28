//! Non-inference Claude Code `stream-json` control-channel quota and live MCP reader.
use crate::{
    discovery::installed_path,
    status_command::{self as cmd, Neutral, INVALID},
    McpInfo, Observation, Quota,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path, process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

pub const PLAN_UNAVAILABLE: &str =
    "Claude Code plan limits are unavailable for this login method.";
pub const AUTH_REQUIRED: &str =
    "Claude Code reports sign-in is required. Use Login to sign in; saved history is preserved.";
const UNAVAILABLE: &str =
    "Claude Code quota unavailable. Check that Claude Code CLI is installed and signed in. No model request was made.";
const MAX_LINE: usize = 256 * 1024;
const MAX_STREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_LINES: usize = 512;

pub const ARGS: &[&str] = &[
    "-p",
    "--no-session-persistence",
    "--settings",
    r#"{"disableAllHooks":true}"#,
    "--output-format",
    "stream-json",
    "--verbose",
    "--input-format",
    "stream-json",
];

#[derive(Clone, Default)]
pub struct ClaudeControlStatus {
    pub observation: Observation,
    pub mcps: Vec<McpInfo>,
}

pub fn status_requests() -> [Value; 3] {
    [
        json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}),
        json!({"type":"control_request","request_id":"usage","request":{"subtype":"get_usage","skip_behaviors":true}}),
        json!({"type":"control_request","request_id":"mcp","request":{"subtype":"mcp_status"}}),
    ]
}

fn parse_window(id: &str, label: &str, value: &Value) -> Result<Option<Quota>, String> {
    if value.is_null() {
        return Ok(None);
    }
    if !value.is_object() {
        return Err(UNAVAILABLE.into());
    }
    let Some(util) = value.get("utilization").filter(|u| !u.is_null()) else {
        return Ok(None);
    };
    let used = util
        .as_f64()
        .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
        .ok_or(UNAVAILABLE)?;
    let remaining_percent = Some(((100.0 - used) * 100.0).round() / 100.0);
    let resets_at = match value.get("resets_at") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let s = raw.as_str().filter(|s| s.len() <= 64).ok_or(UNAVAILABLE)?;
            let dt = DateTime::parse_from_rfc3339(s).map_err(|_| UNAVAILABLE)?;
            Some(
                dt.with_timezone(&Utc)
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
            )
        }
    };
    Ok(Some(Quota {
        id: id.into(),
        label: label.into(),
        remaining_percent,
        resets_at,
        source: "Claude Code native quota".into(),
    }))
}

pub fn parse_usage(v: &Value) -> Result<Observation, String> {
    match v.get("rate_limits_available").and_then(Value::as_bool) {
        Some(false) => {
            return Ok(Observation {
                authentication: Some("available".into()),
                message: Some(PLAN_UNAVAILABLE.into()),
                ..Default::default()
            });
        }
        Some(true) => {}
        None => return Err(UNAVAILABLE.into()),
    }
    let limits = v
        .get("rate_limits")
        .filter(|l| l.is_object())
        .ok_or(UNAVAILABLE)?;
    let mut quotas = Vec::new();
    for (key, id, label) in [
        ("five_hour", "claude:five_hour", "Session (5hr)"),
        ("seven_day", "claude:seven_day", "Weekly (7 day)"),
    ] {
        if let Some(q) = parse_window(id, label, &limits[key])? {
            quotas.push(q);
        }
    }
    let sub_type = v.get("subscription_type");
    let include_sonnet = sub_type.is_none_or(Value::is_null)
        || matches!(sub_type.and_then(Value::as_str), Some("max" | "team"));
    if include_sonnet {
        if let Some(q) = parse_window(
            "claude:seven_day_sonnet",
            "Weekly Sonnet",
            &limits["seven_day_sonnet"],
        )? {
            quotas.push(q);
        }
    }
    if let Some(scoped) = limits.get("model_scoped").and_then(Value::as_array) {
        if scoped.len() > 64 {
            return Err(UNAVAILABLE.into());
        }
        for (i, item) in scoped.iter().enumerate() {
            let display = cmd::label(&item["display_name"]).map_err(|_| UNAVAILABLE)?;
            if let Some(q) = parse_window(
                &format!("claude:model_scoped:{i}"),
                &format!("Weekly {display}"),
                item,
            )? {
                quotas.push(q);
            }
        }
    }
    if quotas.is_empty() {
        return Err(UNAVAILABLE.into());
    }
    Ok(Observation {
        authentication: Some("available".into()),
        quotas,
        message: Some(
            "Claude Code subscription limits reported via non-inference control channel.".into(),
        ),
        ..Default::default()
    })
}

pub fn parse_mcps(v: &Value) -> Result<Vec<McpInfo>, String> {
    let rows = cmd::rows(&v["mcpServers"])?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for row in rows {
        let Ok(name) = cmd::label(&row["name"]) else {
            continue;
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        let status = match row["status"].as_str() {
            Some(
                s @ ("connected" | "pending" | "disabled" | "failed" | "needs_auth"
                | "configured" | "unknown"),
            ) => s,
            Some("needs-auth") => "needs_auth",
            _ => "unknown",
        };
        out.push(McpInfo {
            name,
            status: status.into(),
        });
    }
    Ok(out)
}

fn is_auth_required_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("not logged in")
        || lower.contains("authentication required")
        || lower.contains("login required")
        || lower.contains("please login")
        || lower.contains("claude auth login")
}

async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    total: &mut usize,
) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    loop {
        let bytes = reader.fill_buf().await.map_err(|_| UNAVAILABLE)?;
        if bytes.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Ok(Some(line))
            };
        }
        let n = bytes
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| i + 1);
        *total += n;
        if line.len() + n > MAX_LINE || *total > MAX_STREAM_BYTES {
            return Err(UNAVAILABLE.into());
        }
        let done = bytes[n - 1] == b'\n';
        line.extend_from_slice(&bytes[..n]);
        reader.consume(n);
        if done {
            return Ok(Some(line));
        }
    }
}

pub async fn exchange<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    input: R,
    mut output: W,
) -> Result<ClaudeControlStatus, String> {
    for req in status_requests() {
        let mut bytes = serde_json::to_vec(&req).map_err(|_| UNAVAILABLE)?;
        bytes.push(b'\n');
        output.write_all(&bytes).await.map_err(|_| UNAVAILABLE)?;
    }
    output.flush().await.map_err(|_| UNAVAILABLE)?;

    let mut reader = BufReader::new(input);
    let mut total = 0usize;
    let mut usage_result: Option<Result<Observation, String>> = None;
    let mut mcps_result: Option<Vec<McpInfo>> = None;
    let mut auth_required = false;

    for _ in 0..MAX_LINES {
        let Some(line) = read_bounded_line(&mut reader, &mut total).await? else {
            break;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if value["type"].as_str() != Some("control_response") {
            continue;
        }
        let resp = &value["response"];
        let Some(id) = resp["request_id"].as_str() else {
            continue;
        };
        let subtype = resp["subtype"].as_str();
        match id {
            "init" => {
                if subtype == Some("error")
                    && resp["error"]
                        .as_str()
                        .is_some_and(is_auth_required_error)
                {
                    auth_required = true;
                    break;
                }
            }
            "usage" => {
                if subtype == Some("success") {
                    usage_result = Some(parse_usage(&resp["response"]));
                } else if subtype == Some("error")
                    && resp["error"]
                        .as_str()
                        .is_some_and(is_auth_required_error)
                {
                    auth_required = true;
                    usage_result = Some(Ok(Observation {
                        authentication: Some("required".into()),
                        message: Some(AUTH_REQUIRED.into()),
                        ..Default::default()
                    }));
                } else {
                    usage_result = Some(Err(UNAVAILABLE.into()));
                }
            }
            "mcp" => {
                if subtype == Some("success") {
                    mcps_result = Some(parse_mcps(&resp["response"]).unwrap_or_default());
                } else {
                    mcps_result = Some(Vec::new());
                }
            }
            _ => {}
        }
        if usage_result.is_some() && mcps_result.is_some() {
            break;
        }
    }

    let _ = output.shutdown().await;
    drop(output);

    if auth_required {
        return Ok(ClaudeControlStatus {
            observation: Observation {
                authentication: Some("required".into()),
                message: Some(AUTH_REQUIRED.into()),
                ..Default::default()
            },
            mcps: mcps_result.unwrap_or_default(),
        });
    }
    let observation = match usage_result {
        Some(Ok(obs)) => obs,
        Some(Err(err)) => {
            if let Some(mcps) = mcps_result.as_ref().filter(|m| !m.is_empty()) {
                return Ok(ClaudeControlStatus {
                    observation: Observation {
                        message: Some(err),
                        ..Default::default()
                    },
                    mcps: mcps.clone(),
                });
            }
            return Err(err);
        }
        None => {
            if let Some(mcps) = mcps_result.as_ref().filter(|m| !m.is_empty()) {
                return Ok(ClaudeControlStatus {
                    observation: Observation {
                        message: Some(UNAVAILABLE.into()),
                        ..Default::default()
                    },
                    mcps: mcps.clone(),
                });
            }
            return Err(INVALID.into());
        }
    };
    Ok(ClaudeControlStatus {
        observation,
        mcps: mcps_result.unwrap_or_default(),
    })
}

pub fn is_launchable(path: &Path) -> bool {
    let is_shell_wrapper = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    path.is_absolute()
        && !is_shell_wrapper
        && (!cfg!(windows)
            || path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
}

pub async fn read() -> Result<ClaudeControlStatus, String> {
    let path = installed_path("claude").ok_or(UNAVAILABLE)?;
    read_with_path(&path).await
}

pub async fn read_with_path(path: &Path) -> Result<ClaudeControlStatus, String> {
    read_with_path_timeout(path, Duration::from_secs(15)).await
}

pub async fn read_with_path_timeout(
    path: &Path,
    timeout: Duration,
) -> Result<ClaudeControlStatus, String> {
    if crate::inventory::STATUS_SCAN
        .try_with(|s| s.invalidated.load(std::sync::atomic::Ordering::Acquire))
        .ok()
        .unwrap_or(false)
    {
        return Err("Status access cancelled after permission changed.".into());
    }
    if !is_launchable(path) {
        return Err(UNAVAILABLE.into());
    }
    let cwd = Neutral::create()?;
    let mut command = crate::codex::command(path);
    command
        .args(ARGS)
        .current_dir(&cwd.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| UNAVAILABLE)?;
    let stdin = child.stdin.take().ok_or(UNAVAILABLE)?;
    let stdout = child.stdout.take().ok_or(UNAVAILABLE)?;
    let result = tokio::time::timeout(timeout, exchange(stdout, stdin))
        .await
        .unwrap_or_else(|_| Err(UNAVAILABLE.into()));
    if result.is_ok() {
        if tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    } else {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    result
}
