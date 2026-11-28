use ai_usage_monitor::{
    claude::{exchange, parse_mcps, parse_usage, status_requests, ARGS, AUTH_REQUIRED, PLAN_UNAVAILABLE},
    merge_claude_mcps, merge_claude_usage, ContextInfo, DailyUsage, McpInfo, Observation, Quota,
    Usage,
};
use serde_json::json;

#[test]
fn non_inference_control_args_and_requests_are_allowlisted() {
    assert!(ARGS.contains(&"--no-session-persistence"));
    assert!(ARGS.contains(&r#"{"disableAllHooks":true}"#));
    assert!(ARGS.contains(&"stream-json"));
    let reqs = status_requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0]["type"], "control_request");
    assert_eq!(reqs[0]["request"]["subtype"], "initialize");
    assert_eq!(reqs[1]["request"]["subtype"], "get_usage");
    assert_eq!(reqs[1]["request"]["skip_behaviors"], true);
    assert_eq!(reqs[2]["request"]["subtype"], "mcp_status");
}

#[test]
fn parses_pro_session_and_weekly_rate_limits_into_remaining_quotas() {
    let payload = json!({
        "subscription_type": "pro",
        "rate_limits_available": true,
        "rate_limits": {
            "five_hour": {
                "utilization": 3,
                "resets_at": "2026-11-28T03:19:59.766075+00:00"
            },
            "seven_day": {
                "utilization": 0,
                "resets_at": "2026-11-29T19:59:59.766095+00:00"
            },
            "seven_day_sonnet": null,
            "model_scoped": []
        }
    });
    let obs = parse_usage(&payload).unwrap();
    assert_eq!(obs.authentication.as_deref(), Some("available"));
    assert_eq!(obs.quotas.len(), 2);
    assert_eq!(obs.quotas[0].id, "claude:five_hour");
    assert_eq!(obs.quotas[0].label, "Session (5hr)");
    assert_eq!(obs.quotas[0].remaining_percent, Some(97.0));
    assert_eq!(
        obs.quotas[0].resets_at.as_deref(),
        Some("2026-11-28T03:19:59Z")
    );
    assert_eq!(obs.quotas[0].source, "Claude Code native quota");
    assert_eq!(obs.quotas[1].id, "claude:seven_day");
    assert_eq!(obs.quotas[1].label, "Weekly (7 day)");
    assert_eq!(obs.quotas[1].remaining_percent, Some(100.0));
    assert_eq!(
        obs.quotas[1].resets_at.as_deref(),
        Some("2026-11-29T19:59:59Z")
    );
}

#[test]
fn parses_max_sonnet_and_model_scoped_quotas_and_rejects_invalid_values() {
    let payload = json!({
        "subscription_type": "max",
        "rate_limits_available": true,
        "rate_limits": {
            "five_hour": { "utilization": 25.5, "resets_at": null },
            "seven_day": { "utilization": 10.0, "resets_at": "2026-11-29T19:59:59Z" },
            "seven_day_sonnet": { "utilization": 40.0, "resets_at": "2026-11-29T19:59:59Z" },
            "model_scoped": [
                { "display_name": "Opus", "utilization": 12.0, "resets_at": "2026-11-29T19:59:59Z" }
            ]
        }
    });
    let obs = parse_usage(&payload).unwrap();
    assert_eq!(obs.quotas.len(), 4);
    assert_eq!(obs.quotas[2].label, "Weekly Sonnet");
    assert_eq!(obs.quotas[2].remaining_percent, Some(60.0));
    assert_eq!(obs.quotas[3].label, "Weekly Opus");
    assert_eq!(obs.quotas[3].remaining_percent, Some(88.0));

    let unavailable = parse_usage(&json!({
        "subscription_type": null,
        "rate_limits_available": false,
        "rate_limits": null
    }))
    .unwrap();
    assert!(unavailable.quotas.is_empty());
    assert_eq!(unavailable.authentication.as_deref(), Some("available"));
    assert_eq!(unavailable.message.as_deref(), Some(PLAN_UNAVAILABLE));

    for bad in [
        json!({ "rate_limits_available": true, "rate_limits": { "five_hour": { "utilization": 101 } } }),
        json!({ "rate_limits_available": true, "rate_limits": { "five_hour": { "utilization": -1 } } }),
        json!({ "rate_limits_available": true, "rate_limits": { "five_hour": { "utilization": 10, "resets_at": "not-a-date" } } }),
        json!({ "rate_limits_available": true, "rate_limits": {} }),
    ] {
        assert!(parse_usage(&bad).is_err(), "expected error for {bad}");
    }
}

#[test]
fn parses_live_mcp_statuses_with_spaces_and_normalizes_needs_auth() {
    let mcps = parse_mcps(&json!({
        "mcpServers": [
            { "name": "engram", "status": "connected" },
            { "name": "claude.ai Claude Docs", "status": "pending" },
            { "name": "oauth-server", "status": "needs-auth" },
            { "name": "/bad/path", "status": "connected" }
        ]
    }))
    .unwrap();
    assert_eq!(mcps.len(), 3);
    assert_eq!(mcps[0].name, "engram");
    assert_eq!(mcps[0].status, "connected");
    assert_eq!(mcps[1].name, "claude.ai Claude Docs");
    assert_eq!(mcps[1].status, "pending");
    assert_eq!(mcps[2].name, "oauth-server");
    assert_eq!(mcps[2].status, "needs_auth");
}

#[tokio::test]
async fn control_exchange_correlates_responses_ignores_events_and_handles_auth_and_oversized() {
    let stream = concat!(
        r#"{"type":"system","subtype":"hook_started"}"#,
        "\n",
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"init","response":{"account":{"subscriptionType":"Claude Pro"}}}}"#,
        "\n",
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"usage","response":{"subscription_type":"pro","rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":4,"resets_at":"2026-11-28T03:19:59Z"},"seven_day":{"utilization":0,"resets_at":"2026-11-29T19:59:59Z"}}}}}"#,
        "\n",
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"mcp","response":{"mcpServers":[{"name":"claude.ai Gmail","status":"connected"}]}}}"#,
        "\n"
    );
    let mut out = Vec::new();
    let res = exchange(stream.as_bytes(), &mut out).await.unwrap();
    assert_eq!(res.observation.quotas.len(), 2);
    assert_eq!(res.observation.quotas[0].remaining_percent, Some(96.0));
    assert_eq!(res.mcps.len(), 1);
    assert_eq!(res.mcps[0].name, "claude.ai Gmail");
    let sent: Vec<serde_json::Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(sent.len(), 3);

    let signed_out = concat!(
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"init","response":{}}}"#,
        "\n",
        r#"{"type":"control_response","response":{"subtype":"error","request_id":"usage","error":"Not logged in (SECRET_TOKEN)"}}"#,
        "\n",
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"mcp","response":{"mcpServers":[]}}}"#,
        "\n"
    );
    let auth_res = exchange(signed_out.as_bytes(), Vec::new()).await.unwrap();
    assert_eq!(
        auth_res.observation.authentication.as_deref(),
        Some("required")
    );
    assert_eq!(
        auth_res.observation.message.as_deref(),
        Some(AUTH_REQUIRED)
    );
    assert!(!serde_json::to_string(&auth_res.observation.message)
        .unwrap()
        .contains("SECRET_TOKEN"));

    let oversized = vec![b'x'; 300_000];
    assert!(exchange(oversized.as_slice(), Vec::new()).await.is_err());

    let usage_err_with_mcps = concat!(
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"init","response":{}}}"#,
        "\n",
        r#"{"type":"control_response","response":{"subtype":"error","request_id":"usage","error":"rate limits unsupported (SECRET)"}}"#,
        "\n",
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"mcp","response":{"mcpServers":[{"name":"claude.ai Docs","status":"connected"}]}}}"#,
        "\n"
    );
    let partial = exchange(usage_err_with_mcps.as_bytes(), Vec::new())
        .await
        .unwrap();
    assert!(partial.observation.quotas.is_empty());
    assert_eq!(partial.mcps.len(), 1);
    assert_eq!(partial.mcps[0].name, "claude.ai Docs");
    assert!(!partial
        .observation
        .message
        .as_deref()
        .unwrap_or("")
        .contains("SECRET"));
}

#[test]
fn merges_claude_quotas_local_usage_and_live_mcps_independently() {
    let quota_obs = Observation {
        authentication: Some("available".into()),
        quotas: vec![Quota {
            id: "claude:five_hour".into(),
            label: "Session (5hr)".into(),
            remaining_percent: Some(97.0),
            resets_at: Some("2026-11-28T03:19:59Z".into()),
            source: "Claude Code native quota".into(),
        }],
        ..Default::default()
    };
    let local_obs = Observation {
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 20,
            cached_tokens: 30,
            cache_creation_tokens: Some(10),
            cache_read_tokens: Some(20),
            total_tokens: 60,
            spend_usd: None,
            source: "Local".into(),
            scope: "device".into(),
            as_of: "2026-11-27T20:00:00Z".into(),
            period_start: None,
            period_end: None,
        }),
        history: vec![DailyUsage {
            date: "2026-11-27".into(),
            input_tokens: 10,
            output_tokens: 20,
            cached_tokens: 30,
            cache_creation_tokens: Some(10),
            cache_read_tokens: Some(20),
            total_tokens: 60,
            recorded_responses: Some(1),
        }],
        ..Default::default()
    };

    let merged = merge_claude_usage(Ok(quota_obs.clone()), Ok(local_obs.clone())).unwrap();
    assert_eq!(merged.quotas.len(), 1);
    assert_eq!(merged.usage.as_ref().unwrap().total_tokens, 60);
    assert_eq!(merged.history.len(), 1);

    let quota_only = merge_claude_usage(Ok(quota_obs), Err("no logs".into())).unwrap();
    assert_eq!(quota_only.quotas.len(), 1);
    assert!(quota_only.usage.is_none());

    let local_only = merge_claude_usage(Err("cli failed".into()), Ok(local_obs)).unwrap();
    assert!(local_only.quotas.is_empty());
    assert_eq!(local_only.usage.as_ref().unwrap().total_tokens, 60);

    let with_static_ctx = Ok(Observation {
        context: Some(ContextInfo {
            mcps: vec![
                McpInfo {
                    name: "engram".into(),
                    status: "configured".into(),
                },
                McpInfo {
                    name: "local-only".into(),
                    status: "configured".into(),
                },
            ],
            skills: vec!["skill-a".into()],
            note: "Local".into(),
        }),
        ..Default::default()
    });
    let merged_ctx = merge_claude_mcps(
        with_static_ctx,
        vec![
            McpInfo {
                name: "engram".into(),
                status: "connected".into(),
            },
            McpInfo {
                name: "claude.ai Gmail".into(),
                status: "connected".into(),
            },
        ],
    )
    .unwrap();
    let ctx = merged_ctx.context.unwrap();
    assert_eq!(ctx.skills, vec!["skill-a"]);
    assert_eq!(ctx.mcps.len(), 3);
    assert_eq!(
        ctx.mcps.iter().find(|m| m.name == "engram").unwrap().status,
        "connected"
    );
    assert!(ctx
        .mcps
        .iter()
        .any(|m| m.name == "claude.ai Gmail" && m.status == "connected"));
    assert!(ctx
        .mcps
        .iter()
        .any(|m| m.name == "local-only" && m.status == "configured"));

    let auth_req_quota = Observation {
        authentication: Some("required".into()),
        message: Some(AUTH_REQUIRED.into()),
        ..Default::default()
    };
    let local_with_usage = Observation {
        usage: Some(Usage {
            input_tokens: 5,
            output_tokens: 5,
            cached_tokens: 0,
            cache_creation_tokens: Some(0),
            cache_read_tokens: Some(0),
            total_tokens: 10,
            spend_usd: None,
            source: "Local".into(),
            scope: "device".into(),
            as_of: "2026-11-27T20:00:00Z".into(),
            period_start: None,
            period_end: None,
        }),
        ..Default::default()
    };
    let auth_merged = merge_claude_usage(Ok(auth_req_quota), Ok(local_with_usage)).unwrap();
    assert_eq!(auth_merged.authentication.as_deref(), Some("required"));
    assert_eq!(auth_merged.message.as_deref(), Some(AUTH_REQUIRED));
    assert_eq!(auth_merged.usage.unwrap().total_tokens, 10);
}

#[tokio::test]
async fn read_with_path_rejects_relative_and_shell_wrappers() {
    use ai_usage_monitor::claude::{is_launchable, read_with_path};
    use std::path::Path;

    for bad in [
        Path::new("claude"),
        Path::new("/tmp/claude.cmd"),
        Path::new("/tmp/claude.BAT"),
    ] {
        assert!(!is_launchable(bad));
        assert!(read_with_path(bad).await.is_err());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn synthetic_claude_process_has_neutral_cwd_redacted_errors_bounds_and_reaps_timeout() {
    use ai_usage_monitor::claude::{read_with_path, read_with_path_timeout};
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

    let dir = std::env::temp_dir().join(format!("claude-ctrl-fixture-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("claude");
    let write = |body: &str| {
        fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    };

    // 1. Valid stream-json control responses with neutral cwd check
    let cwd_file = dir.join("cwd.txt");
    let args_file = dir.join("args.txt");
    write(&format!(
        "printf '%s' \"$PWD\" > '{}'\nprintf '%s\\n' \"$@\" > '{}'\n\
         printf '%s\\n' '{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"init\",\"response\":{{}}}}}}'\n\
         printf '%s\\n' '{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"usage\",\"response\":{{\"subscription_type\":\"pro\",\"rate_limits_available\":true,\"rate_limits\":{{\"five_hour\":{{\"utilization\":7,\"resets_at\":\"2026-11-28T03:19:59Z\"}},\"seven_day\":{{\"utilization\":1,\"resets_at\":\"2026-11-29T19:59:59Z\"}}}}}}}}}}'\n\
         printf '%s\\n' '{{\"type\":\"control_response\",\"response\":{{\"subtype\":\"success\",\"request_id\":\"mcp\",\"response\":{{\"mcpServers\":[{{\"name\":\"engram\",\"status\":\"connected\"}}]}}}}}}'\n",
        cwd_file.display(),
        args_file.display()
    ));
    let ok = read_with_path(&bin).await.unwrap();
    assert_eq!(ok.observation.quotas.len(), 2);
    assert_eq!(ok.observation.quotas[0].remaining_percent, Some(93.0));
    assert_eq!(ok.mcps.len(), 1);
    let recorded_cwd = fs::read_to_string(&cwd_file).unwrap();
    assert!(recorded_cwd.contains("ai-status-"));
    assert!(!std::path::Path::new(&recorded_cwd).exists());
    let recorded_args: Vec<String> = fs::read_to_string(&args_file)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(recorded_args, ARGS);

    // 2. Non-zero exit / private stderr never leaks
    write("printf 'SECRET_OUT'; printf 'SECRET_ERR' >&2; exit 2");
    let err = read_with_path(&bin).await.err().unwrap();
    assert!(!err.contains("SECRET_OUT") && !err.contains("SECRET_ERR"));

    // 3. Flooding stdout fails closed
    write(&format!("while :; do printf '{}'; done", "x".repeat(1024)));
    assert!(read_with_path(&bin).await.is_err());

    // 4. Timed-out child is killed and reaped
    let pidfile = dir.join("pid");
    write(&format!(
        "echo $$ > '{}'; exec /bin/sleep 60",
        pidfile.display()
    ));
    assert!(read_with_path_timeout(&bin, Duration::from_millis(150))
        .await
        .is_err());
    let pid: i32 = fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(
        unsafe { libc::kill(pid, 0) },
        -1,
        "timed-out claude child must be reaped"
    );

    fs::remove_dir_all(dir).unwrap();
}
