//! `usagewatch` — the Continuum Resource Observatory command line.
//!
//! Reporting and notification across every paid subscription and API account,
//! flagging both scarcity ("approaching a limit") and perishability
//! ("might as well use it before it resets").
//!
//! Core knows no vendor. Providers are `usage-probe-*` executables on `PATH`.

use clap::{Parser, Subcommand};
use color_eyre::eyre::Result;

use continuum_usage_core::{
    discover::{self, Probe},
    envelope::{FailureKind, Outcome, SideEffect},
    policy::{self, Policy},
    notify::{self, DedupLog},
    render,
    store::Store,
};

#[derive(Parser)]
#[command(
    name = "usagewatch",
    about = "Cross-provider usage, limit and opportunity monitoring",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show the latest reading for every provider (default).
    Status,
    /// Run probes and store fresh observations.
    Refresh {
        /// Only this probe, by bare name (e.g. `claude`).
        #[arg(long)]
        probe: Option<String>,
        /// Respect the cadence gate instead of forcing a run. Use for timers:
        /// it stops a quota-consuming probe being driven like a file reader.
        #[arg(long)]
        scheduled: bool,
        /// Show which probes would run or be skipped; no probe is started and nothing is stored.
        #[arg(long)]
        dry_run: bool,
    },
    /// Only what is worth interrupting for.
    Alerts,
    /// Deliver desktop notifications for anything not already announced.
    Notify {
        /// Decide and print, but deliver nothing and remember nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// List the probes discovered on PATH.
    Probes,
    /// Print the newest stored envelope for a probe, verbatim.
    Raw {
        #[arg(long)]
        probe: String,
    },
    /// Store health: conflict files skipped, quarantined rows, parse failures.
    Doctor,
    /// One-off v1 migration: quarantine `unknown-machine.jsonl`.
    Migrate,
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Status);
    let explicit_probes: Option<Vec<Probe>> = match &command {
        Command::Refresh {
            probe: Some(want), ..
        } => {
            let discovered = discover::discover();
            if !discovered.iter().any(|p| p.name == *want) {
                if discovered.is_empty() {
                    color_eyre::eyre::bail!(
                        "unknown probe `{}`: no probes found on PATH",
                        want
                    );
                }
                let known: Vec<&str> =
                    discovered.iter().map(|p| p.name.as_str()).collect();
                color_eyre::eyre::bail!(
                    "unknown probe `{}` (known probes: {})",
                    want,
                    known.join(", ")
                );
            }
            Some(discovered.into_iter().filter(|p| p.name == *want).collect())
        }
        _ => None,
    };
    let store = Store::open_default()?;
    let policy = Policy::default();
    let now = chrono::Utc::now().timestamp();

    match command {
        Command::Status => {
            // Readings, not cadence markers — a skip means the existing reading
            // is still fresh, so blanking the view would be backwards.
            let history = store.read_all()?.rows;
            let base = policy::baselines(&history, &policy);
            let latest: Vec<_> = store.latest_reading_per_probe()?.into_values().collect();
            print!("{}", render::status(&latest, &base, &policy, now));
        }

        Command::Alerts => {
            let history = store.read_all()?.rows;
            let base = policy::baselines(&history, &policy);
            let latest: Vec<_> = store.latest_reading_per_probe()?.into_values().collect();
            let alerts = render::alerts(&latest, &base, &policy, now);
            if alerts.is_empty() {
                println!("Nothing to flag.");
            }
            for line in alerts {
                println!("{line}");
            }
        }

        Command::Notify { dry_run } => {
            let latest: Vec<_> = store.latest_reading_per_probe()?.into_values().collect();
            let base = policy::baselines(&store.read_all()?.rows, &policy);
            let events = notify::events(&latest, &base, &policy, now);
            // Must not fall back to a placeholder: two unresolvable machines
            // would share one dedup log and silently suppress each other's
            // alerts. Identity that can fail open is not identity.
            let Some(machine) = Store::machine_id() else {
                println!(
                    "machine identity could not be resolved — refusing to notify, \
                     because a shared dedup log would suppress alerts across machines. \
                     Set CONTINUUM_MACHINE_ID."
                );
                return Ok(());
            };
            let mut log = DedupLog::load(&store.state_dir_public(), &machine);

            let mut sent = 0;
            for event in &events {
                if log.already_sent(&event.id) {
                    continue;
                }
                if dry_run {
                    println!("would send: {} — {}", event.title, event.body);
                } else {
                    notify::deliver(event)?;
                    log.mark(&event.id, now);
                    println!("sent: {} — {}", event.title, event.body);
                }
                sent += 1;
            }
            if !dry_run {
                log.save(now)?;
            }
            if sent == 0 {
                println!("nothing new to announce ({} event(s) already seen)", events.len());
            }
        }

        Command::Probes => {
            let probes = discover::discover();
            if probes.is_empty() {
                println!(
                    "No probes found. Core discovers executables named `{}*` on PATH.",
                    discover::PROBE_PREFIX
                );
            }
            let meta = store.probe_meta();
            for p in probes {
                let m = meta.get(&p.name);
                println!(
                    "{:<10} {:<45} cost={:?}",
                    p.name,
                    p.path.display(),
                    m.and_then(|m| m.last_side_effect)
                );
            }
        }

        Command::Refresh { scheduled, dry_run, .. } => {
            let probes = explicit_probes.unwrap_or_else(discover::discover);

            if probes.is_empty() {
                println!("No matching probes on PATH.");
                return Ok(());
            }

            let meta = store.probe_meta();
            if dry_run {
                let explicit = !scheduled;
                let mut would_run = 0usize;
                let mut would_skip = 0usize;
                for p in &probes {
                    let probe_meta = meta.get(&p.name);
                    let cost = cost_label(probe_meta.and_then(|m| m.last_side_effect));
                    match discover::may_run(probe_meta, &policy, now, explicit) {
                        Ok(()) => {
                            println!("{:<10} would run; last known cost: {cost}", p.name);
                            would_run += 1;
                        }
                        Err(wait) => {
                            println!(
                                "{:<10} would be skipped for another {wait} s; last known cost: {cost}",
                                p.name
                            );
                            would_skip += 1;
                        }
                    }
                }
                println!(
                    "Dry run: {would_run} would run, {would_skip} would be skipped. No probe was started and nothing was stored."
                );
                return Ok(());
            }

            let previous = store.latest_per_probe()?;
            for p in &probes {
                // An explicit refresh is the user asking; a scheduled run is not.
                let explicit = !scheduled;
                let (observation, actually_ran) =
                    match discover::may_run(meta.get(&p.name), &policy, now, explicit) {
                        Ok(()) => (discover::run(p), true),
                        Err(wait) => (discover::skipped(p, wait), false),
                    };

                // Capture before `append` takes ownership.
                let side_effect = observation.side_effect();
                let summary = outcome_summary(&observation.outcome);

                // Record at most one consecutive skip per probe. A timer firing
                // more often than a probe's interval would otherwise bury real
                // history under thousands of identical cadence markers, while
                // still leaving the gap explained by the first one.
                let last_was_skip = previous
                    .get(&p.name)
                    .map(|row| {
                        matches!(
                            &row.observation.outcome,
                            Outcome::Failure { kind: FailureKind::SkippedByCadence, .. }
                        )
                    })
                    .unwrap_or(false);

                if !actually_ran && last_was_skip {
                    println!("{:<10} {summary} (not re-recorded)", p.name);
                } else {
                    match store.append(observation) {
                        Ok(_) => println!("{:<10} {summary}", p.name),
                        Err(e) => println!("{:<10} NOT STORED — {e}", p.name),
                    }
                }

                // Only a real run advances the clock. Stamping it on a skip
                // would push the next allowed run forward on every poll, so a
                // timer firing faster than the interval would starve a costly
                // probe permanently — it could never become due.
                if actually_ran {
                    store.record_probe_run(&p.name, side_effect)?;
                }
            }
        }

        Command::Raw { probe } => match store.latest_reading_per_probe()?.get(&probe) {
            Some(row) => println!("{}", serde_json::to_string_pretty(row)?),
            None => println!("No stored observation for probe `{probe}`."),
        },

        Command::Doctor => {
            let report = store.read_all()?;
            println!("store:              {}", store.root().display());
            println!("observations:       {}", report.rows.len());
            println!("malformed rows:     {}", report.malformed);
            println!("quarantined rows:   {}", report.quarantined);
            println!("unreadable files:   {}", report.unreadable_files.len());
            for name in &report.unreadable_files {
                println!("  ! {name}");
            }
            println!(
                "sync-conflict files skipped: {}",
                report.sync_conflicts_skipped.len()
            );
            for name in &report.sync_conflicts_skipped {
                println!("  ! {name}");
            }
            match Store::machine_id() {
                Some(m) => println!("machine id:         {m}"),
                None => println!("machine id:         UNRESOLVED — writes will be quarantined"),
            }
            println!("probes on PATH:     {}", discover::discover().len());
        }

        Command::Migrate => {
            let moved = store.quarantine_v1_unknown_machine()?;
            println!(
                "quarantined {moved} unattributable v1 row(s) from unknown-machine.jsonl\n\
                 (excluded from aggregation by design — a short history you can attribute\n\
                  beats a longer one you cannot)"
            );

            let fold = store.fold_machine_ids()?;
            if fold.is_empty() {
                println!("machine ids: already folded, nothing to do");
            } else {
                println!(
                    "machine ids: folded to lower case — {} row(s) rewritten, {} file(s) renamed",
                    fold.rows_rewritten,
                    fold.files_renamed.len()
                );
                for r in &fold.files_renamed {
                    println!("  {r}");
                }
            }
            // Conflicts are the case-sensitive shape of the same bug: two real
            // files, two sequence counters. Reported loudly rather than merged.
            for c in &fold.conflicts {
                eprintln!("CONFLICT: {c}");
            }
        }
    }

    Ok(())
}

fn outcome_summary(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Ok { resources, .. } => format!("ok, {} resource(s)", resources.len()),
        Outcome::Failure { kind, message, .. } => {
            let normalized = message.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut chars = normalized.chars();
            let head: String = chars.by_ref().take(100).collect();
            if chars.next().is_some() {
                format!("{kind:?}: {head}…")
            } else {
                format!("{kind:?}: {head}")
            }
        }
    }
}

fn cost_label(side_effect: Option<SideEffect>) -> &'static str {
    match side_effect {
        Some(SideEffect::Passive) => "passive",
        Some(SideEffect::RequestConsuming) => "request-consuming",
        Some(SideEffect::QuotaConsuming) => "quota-consuming",
        Some(SideEffect::Chargeable) => "chargeable",
        None => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;
    use clap::CommandFactory;
    use continuum_usage_core::envelope::{Facets, KindHint, Resource, SideEffect};

    #[test]
    fn cli_definition_is_sound() {
        Cli::command().debug_assert();
    }

    #[test]
    fn bare_invocation_leaves_subcommand_none() {
        let cli = Cli::try_parse_from(["usagewatch"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn refresh_with_probe_and_scheduled() {
        let cli = Cli::try_parse_from([
            "usagewatch",
            "refresh",
            "--probe",
            "claude",
            "--scheduled",
        ])
        .unwrap();
        match cli.command {
            Some(Command::Refresh { probe, scheduled, .. }) => {
                assert_eq!(probe.as_deref(), Some("claude"));
                assert!(scheduled);
            }
            _ => panic!("expected Command::Refresh"),
        }
    }

    #[test]
    fn refresh_defaults() {
        let cli = Cli::try_parse_from(["usagewatch", "refresh"]).unwrap();
        match cli.command {
            Some(Command::Refresh { probe, scheduled, .. }) => {
                assert_eq!(probe, None);
                assert!(!scheduled);
            }
            _ => panic!("expected Command::Refresh"),
        }
    }

    #[test]
    fn notify_dry_run() {
        let cli = Cli::try_parse_from(["usagewatch", "notify", "--dry-run"]).unwrap();
        match cli.command {
            Some(Command::Notify { dry_run }) => assert!(dry_run),
            _ => panic!("expected Command::Notify"),
        }
    }

    #[test]
    fn raw_requires_probe() {
        let err = match Cli::try_parse_from(["usagewatch", "raw"]) {
            Ok(_) => panic!("expected raw without --probe to fail"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), ErrorKind::MissingRequiredArgument);
    }

    #[test]
    fn raw_with_probe() {
        let cli = Cli::try_parse_from(["usagewatch", "raw", "--probe", "claude"]).unwrap();
        match cli.command {
            Some(Command::Raw { probe }) => assert_eq!(probe, "claude"),
            _ => panic!("expected Command::Raw"),
        }
    }

    fn sample_resource() -> Resource {
        Resource {
            id: "res-1".into(),
            label: "Sample".into(),
            kind_hint: KindHint::Opaque,
            facets: Facets::default(),
            vendor_status: None,
            vendor_representative: false,
        }
    }

    #[test]
    fn outcome_summary_ok_zero_resources() {
        let outcome = Outcome::Ok {
            side_effect: SideEffect::Passive,
            cost: None,
            resources: Vec::new(),
            raw: None,
        };
        assert_eq!(outcome_summary(&outcome), "ok, 0 resource(s)");
    }

    #[test]
    fn outcome_summary_ok_one_resource() {
        let outcome = Outcome::Ok {
            side_effect: SideEffect::Passive,
            cost: None,
            resources: vec![sample_resource()],
            raw: None,
        };
        assert_eq!(outcome_summary(&outcome), "ok, 1 resource(s)");
    }

    #[test]
    fn outcome_summary_short_failure_unchanged() {
        let outcome = Outcome::Failure {
            kind: FailureKind::NetworkFailure,
            message: "timed out".into(),
            raw: None,
        };
        assert_eq!(outcome_summary(&outcome), "NetworkFailure: timed out");
    }

    #[test]
    fn outcome_summary_failure_exact_100_chars_no_ellipsis() {
        let text = "a".repeat(100);
        let outcome = Outcome::Failure {
            kind: FailureKind::ProviderOutage,
            message: text.clone(),
            raw: None,
        };
        assert_eq!(outcome_summary(&outcome), format!("ProviderOutage: {text}"));
    }

    #[test]
    fn outcome_summary_failure_101_chars_truncates_with_ellipsis() {
        let outcome = Outcome::Failure {
            kind: FailureKind::ProviderOutage,
            message: "a".repeat(101),
            raw: None,
        };
        assert_eq!(
            outcome_summary(&outcome),
            format!("ProviderOutage: {}…", "a".repeat(100))
        );
    }

    #[test]
    fn outcome_summary_failure_multibyte_chars_truncates_by_char_count() {
        assert_eq!("é".len(), 2);
        let outcome = Outcome::Failure {
            kind: FailureKind::MalformedResponse,
            message: "é".repeat(150),
            raw: None,
        };
        assert_eq!(
            outcome_summary(&outcome),
            format!("MalformedResponse: {}…", "é".repeat(100))
        );
    }

    #[test]
    fn outcome_summary_failure_normalizes_whitespace() {
        let outcome = Outcome::Failure {
            kind: FailureKind::NetworkFailure,
            message: "  \tline one\n\nline\t\ttwo   line three\r\n  ".into(),
            raw: None,
        };
        assert_eq!(
            outcome_summary(&outcome),
            "NetworkFailure: line one line two line three"
        );
    }

    #[test]
    fn outcome_summary_failure_normalizes_before_truncating() {
        let left = "a".repeat(50);
        let right = "b".repeat(49);
        let outcome = Outcome::Failure {
            kind: FailureKind::ProviderOutage,
            message: format!("  {left}   {right}  "),
            raw: None,
        };
        assert_eq!(
            outcome_summary(&outcome),
            format!("ProviderOutage: {left} {right}")
        );
    }
}
