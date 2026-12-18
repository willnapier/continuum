//! Grok account allowance from `grok usage` without a session ID.
//!
//! Grok owns sign-in and talks to its background service. The probe makes
//! no HTTP calls. The command omits product shares, wallet and top-up.
//! The shared week covers all devices. Only the Build sample is local.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use continuum_usage_core::envelope::{
    Facets, FailureKind, KindHint, Measure, MeterScope, Observation, Outcome, Resource, SideEffect,
};
use continuum_usage_core::{masked_launch, smoke};

const WEEK: i64 = 7 * 86_400;
const TEAM: &str = "Usage limits are managed by your team.";
const PROBE: &str = "grok";
const PROVIDER: &str = "xai";
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> ExitCode {
    let obs = probe();
    println!(
        "{}",
        serde_json::to_string(&obs).expect("envelope serialises")
    );
    match obs.outcome {
        Outcome::Ok { .. } => ExitCode::SUCCESS,
        Outcome::Failure { .. } => ExitCode::FAILURE,
    }
}

fn fail(kind: FailureKind, msg: impl Into<String>) -> Observation {
    Observation::failure(PROBE, VERSION, PROVIDER, kind, msg)
}

/// Historical conversion for comparing local samples, never a wallet balance.
const TICKS_PER_CREDIT: f64 = 6.0e7;

#[derive(Default)]
struct Totals {
    input: u64,
    output: u64,
    cached: u64,
    turns: u64,
    sessions: u64,
    calls: u64,
    ticks: u64,
}

impl Totals {
    fn tokens(&self) -> u64 {
        self.input + self.output
    }
}

/// Pull the usage block out of one `updates.jsonl` line.
///
/// The record is `params.update.usage` with **camelCase** fields. An earlier
/// version of this probe guessed `turn_completed.usage` with snake_case and
/// silently summed zero for every session — which is why `extract` is a named,
/// tested function rather than an inline chain.
fn extract(line: &str) -> Option<(serde_json::Value, i64)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let usage = v.pointer("/params/update/usage")?.clone();
    // Seconds, not millis — `_meta.agentTimestampMs` is the millisecond one.
    let ts = v.get("timestamp").and_then(|t| t.as_i64()).unwrap_or(0);
    Some((usage, ts))
}

/// Walk `~/.grok/sessions/**/updates.jsonl`, summing completed turns since
/// `since_unix`.
fn scan(root: &Path, since_unix: i64) -> Totals {
    let mut t = Totals::default();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            // Stay within the sample. Never follow a link masquerading as
            // a session directory or update log, or block on a named pipe.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(path);
                continue;
            }
            if !kind.is_file() || entry.file_name() != "updates.jsonl" {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut counted_session = false;
            for line in text.lines() {
                if !line.contains("turn_completed") {
                    continue;
                }
                // Filter on the record's own timestamp, not the file's mtime:
                // a long-lived session file spans weeks, so mtime would either
                // include the whole file or exclude all of it.
                let Some((usage, ts)) = extract(line) else {
                    continue;
                };
                if ts < since_unix {
                    continue;
                }
                t.turns += 1;
                if !counted_session {
                    t.sessions += 1;
                    counted_session = true;
                }
                let n = |k: &str| usage.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
                t.input += n("inputTokens");
                t.output += n("outputTokens");
                t.cached += n("cachedReadTokens");
                t.calls += n("modelCalls");
                t.ticks += n("costUsdTicks");
            }
        }
    }
    t
}

fn iso_week_start_unix(now: DateTime<Utc>) -> i64 {
    now.date_naive()
        .week(chrono::Weekday::Mon)
        .first_day()
        .and_hms_opt(0, 0, 0)
        .map(|d| d.and_utc().timestamp())
        .unwrap_or(0)
}

fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M tokens", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k tokens", n / 1_000)
    } else {
        format!("{n} tokens")
    }
}

/// Local CLI sessions on *this host*. Never remaining capacity: the phone,
/// the other machine, and grok.com are invisible here.
fn host_mix(totals: &Totals) -> Option<Resource> {
    if totals.sessions == 0 {
        return None;
    }
    let status = format!(
        "{} sessions · {} on this host this week — sample, not remaining capacity",
        totals.sessions,
        format_tokens(totals.tokens())
    );
    Some(Resource {
        id: "grok-host-mix".to_string(),
        label: "This host (Build mix)".to_string(),
        kind_hint: KindHint::Consumption,
        facets: Facets {
            consumed: Some(Measure::new(totals.sessions as f64, "sessions")),
            expires_unused: Some(false),
            ..Default::default()
        },
        vendor_status: Some(status),
        vendor_representative: false,
    })
}

fn run_usage() -> Result<smoke::Run, String> {
    let grok = smoke::resolve_bin("CONTINUUM_GROK_BIN", "grok")?;
    let mut cmd = masked_launch::harness_command(grok)?;
    // The CLI prints local wall time with no offset. Request UTC so a
    // repeated hour at the end of daylight saving is unambiguous.
    cmd.arg("usage").env("TZ", "UTC");
    smoke::run_with_deadline(cmd, Duration::from_secs(30))
}

/// The output omits both year and seconds. Accept only a minute within
/// this weekly window, including the current minute and a January rollover.
fn reset_unix(text: &str, now: DateTime<Utc>) -> Option<i64> {
    let minute = now.timestamp().div_euclid(60) * 60;
    [now.year(), now.year() + 1].into_iter().find_map(|year| {
        let date =
            NaiveDateTime::parse_from_str(&format!("{year} {text}"), "%Y %B %d, %H:%M").ok()?;
        let reset = date.and_utc().timestamp();
        (minute..=minute + WEEK).contains(&reset).then_some(reset)
    })
}

#[derive(Debug, PartialEq)]
enum Usage<'a> {
    Team,
    Weekly {
        plan: &'a str,
        used: f64,
        reset: i64,
    },
}

fn parse_usage(text: &str, now: DateTime<Utc>) -> Option<Usage<'_>> {
    if text.trim() == TEAM {
        return Some(Usage::Team);
    }
    let mut lines = text.trim().lines().map(str::trim);
    let plan = lines.next()?.strip_prefix("Plan:")?.trim();
    let percent = lines
        .next()?
        .strip_prefix("Weekly limit:")?
        .trim()
        .strip_suffix('%')?;
    let reset = reset_unix(lines.next()?.strip_prefix("Next reset:")?.trim(), now)?;
    if plan.is_empty()
        || lines.next().is_some()
        || !percent.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let used: f64 = percent.parse().ok()?;
    (0.0..=100.0)
        .contains(&used)
        .then_some(Usage::Weekly { plan, used, reset })
}

fn unavailable(reason: &str) -> Observation {
    fail(
        FailureKind::NetworkFailure,
        format!("grok usage unavailable: {reason}"),
    )
}

fn malformed(run: &smoke::Run) -> Observation {
    let source = if run.stdout.trim().is_empty()
        || (run.exit_code != Some(0) && !run.stderr.trim().is_empty())
    {
        &run.stderr
    } else {
        &run.stdout
    };
    let excerpt: String = source
        .trim()
        .lines()
        .take(3)
        .collect::<Vec<_>>()
        .join(" | ")
        .chars()
        .take(240)
        .collect();
    fail(
        FailureKind::MalformedResponse,
        format!(
            "unexpected grok usage reply (exit {:?}): {excerpt:?}",
            run.exit_code
        ),
    )
}

fn probe() -> Observation {
    let run = match run_usage() {
        Ok(run) => run,
        Err(e) => return unavailable(&e),
    };
    if masked_launch::child_end(run.exit_code) != masked_launch::ChildEnd::HarnessExited {
        return unavailable("launcher failed or command interrupted");
    }
    if run.exit_code == Some(1) {
        let error = run.stderr.to_ascii_lowercase();
        if error.contains("not signed in") {
            return fail(
                FailureKind::InvalidCredentials,
                "not signed in — run `grok login`",
            );
        }
        if error.contains("can't show your plan's usage here yet") {
            return unavailable("shell route — run /usage inside grok instead");
        }
        if error.contains("background service") && error.contains("can't report usage yet") {
            return unavailable("background service too old to report usage");
        }
    }
    if run.exit_code != Some(0) {
        return malformed(&run);
    }
    let now = Utc::now();
    let Some(usage) = parse_usage(&run.stdout, now) else {
        return malformed(&run);
    };

    let (resource, plan, since_unix, window_kind) = match usage {
        Usage::Weekly { plan, used, reset } => (
            Resource {
                id: "grok-week".into(),
                label: "Grok (shared weekly)".into(),
                kind_hint: KindHint::ResetWindow,
                facets: Facets {
                    utilization: Some(used / 100.0),
                    resets_at: Some(reset),
                    window_secs: Some(WEEK),
                    expires_unused: Some(true),
                    ..Default::default()
                },
                vendor_status: None,
                vendor_representative: true,
            },
            Some(plan),
            reset - WEEK,
            "vendor-current-period",
        ),
        Usage::Team => (
            Resource {
                id: "grok-team".into(),
                label: "Grok".into(),
                kind_hint: KindHint::Opaque,
                facets: Facets::default(),
                vendor_status: Some(TEAM.into()),
                vendor_representative: false,
            },
            None,
            iso_week_start_unix(now),
            "iso-week-proxy",
        ),
    };
    let t = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|home| scan(&Path::new(&home).join(".grok/sessions"), since_unix))
        .unwrap_or_default();
    let mut resources = vec![resource];
    resources.extend(host_mix(&t));

    let mut obs = Observation::ok(
        PROBE,
        VERSION,
        PROVIDER,
        SideEffect::RequestConsuming,
        resources,
    );
    obs.assistant = Some("grok".to_string());
    obs.account = Some(if plan.is_some() { "unified" } else { "xai" }.into());
    obs.scope = MeterScope::Account;
    if let Outcome::Ok { raw, .. } = &mut obs.outcome {
        *raw = Some(serde_json::json!({
            "plan": plan,
            "window": window_kind,
            "window_start_unix": since_unix,
            "note": "wallet and auto top-up not read: grok usage does not report them; see grok.com usage or `/usage manage`",
            "turns": t.turns,
            "sessions": t.sessions,
            "model_calls": t.calls,
            "input_tokens": t.input,
            "output_tokens": t.output,
            "cached_read_tokens": t.cached,
            "cost_usd_ticks": t.ticks,
            "credits_estimate": t.ticks as f64 / TICKS_PER_CREDIT,
        }));
    }
    obs
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use continuum_usage_core::policy::{assess, AxisState, Policy};

    #[test]
    fn new_year_and_minute_precision() {
        let now = Utc.with_ymd_and_hms(2031, 12, 30, 8, 15, 44).unwrap();
        let next = Utc.with_ymd_and_hms(2032, 1, 3, 9, 0, 0).unwrap();
        assert_eq!(reset_unix("January 3, 09:00", now), Some(next.timestamp()));
        assert_eq!(
            reset_unix("December 30, 08:15", now),
            Some(now.timestamp() - 44)
        );
        assert_eq!(reset_unix("December 30, 08:14", now), None);
        assert_eq!(reset_unix("January 6, 08:16", now), None);
        assert_eq!(reset_unix("February 30, 00:00", now), None);
    }

    #[test]
    fn refuse_bad_or_ambiguous_readings() {
        let now = Utc.with_ymd_and_hms(2032, 2, 28, 12, 0, 0).unwrap();
        let reply =
            |p: &str| format!("Plan: Demo\nWeekly limit: {p}\nNext reset: February 29, 14:00");
        for p in ["0%", "0.16%", "100%"] {
            assert!(parse_usage(&reply(p), now).is_some());
        }
        for p in ["-1%", "101%", "NaN%", "1e1%", "30", "30% left", ""] {
            assert_eq!(parse_usage(&reply(p), now), None);
        }
        let good = reply("12%");
        assert_eq!(parse_usage(&good.replace("Demo", ""), now), None);
        assert_eq!(
            parse_usage(&format!("{good}\nWeekly limit: 98%"), now),
            None
        );
        assert_eq!(parse_usage("Plan: Demo\nWeekly limit: 5%", now), None);
        assert_eq!(parse_usage(&good.replace("14:00", "n/a"), now), None);
        assert_eq!(parse_usage(&format!("{TEAM}\n{good}"), now), None);
    }

    #[test]
    fn extract_uses_camel_case_and_unix_seconds() {
        let (usage, ts) = extract(r#"{"timestamp":1234567890,"params":{"update":{"sessionUpdate":"turn_completed","usage":{"inputTokens":18,"costUsdTicks":42}}}}"#).unwrap();
        assert_eq!(usage["inputTokens"], 18);
        assert_eq!(usage["costUsdTicks"], 42);
        assert_eq!(ts, 1_234_567_890);
        assert!(extract("{}").is_none());
        assert!(extract("not json").is_none());
    }

    #[test]
    fn host_mix_is_a_sample_not_remaining_capacity() {
        let t = Totals {
            sessions: 15,
            input: 1_152_502,
            output: 145_791,
            ..Default::default()
        };
        let r = host_mix(&t).expect("mix");
        assert_eq!(r.id, "grok-host-mix");
        assert!(r.facets.work_units.is_empty());
        let status = r.vendor_status.expect("status");
        assert!(status.contains("15 sessions"), "{status}");
        assert!(status.contains("this host"), "{status}");
        assert!(status.contains("not remaining capacity"), "{status}");
        assert!(host_mix(&Totals::default()).is_none());
    }

    #[test]
    fn consumption_only_resource_is_never_healthy() {
        let r = Resource {
            id: "grok-host-mix".into(),
            label: "Grok".into(),
            kind_hint: KindHint::Consumption,
            facets: Facets {
                consumed: Some(Measure::new(1_000.0, "tokens")),
                ..Default::default()
            },
            vendor_status: None,
            vendor_representative: false,
        };
        let a = assess(&r, &Policy::default(), 1_000_000, 0);
        assert_eq!(a.scarcity, AxisState::NotAssessable);
        assert_ne!(a.scarcity, AxisState::Inapplicable);
        assert_ne!(a.scarcity, AxisState::Healthy);
    }
}
