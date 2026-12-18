//! Allowlisted JSON compatibility and bounded, terminal-safe usage presentation.
use crate::{
    domain::account::{AccountSnapshot, AccountStatus},
    domain::account_usage::{Metric, ResetOutcome, ResetReport},
};
use serde::Serialize;
use std::collections::BTreeMap;

/// Labels are data, never terminal commands; also hide bidi overrides and separators.
pub(super) fn terminal(value: &str) -> String {
    let mut chars = value.chars();
    let mut safe: String = chars
        .by_ref()
        .take(160)
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    if chars.next().is_some() {
        safe.push_str("...");
    }
    safe
}

fn metric(value: &Metric<impl std::fmt::Display>) -> String {
    match value {
        Metric::Known(value) => terminal(&value.to_string()),
        Metric::Unknown => "unknown".into(),
        Metric::Unsupported => "unsupported".into(),
    }
}

pub(super) fn reset_table(report: &ResetReport) -> String {
    let mut text = format!(
        "BANKED quota reset: provider={} account={}\nAvailable banked resets: {}\n\
         This consumes a banked reset, not a credit purchase or a scheduled quota reset.\n",
        terminal(&report.provider),
        terminal(&report.account_id),
        metric(&report.available),
    );
    if report.preview {
        text.push_str("PREVIEW ONLY: no reset requested. Add --yes to confirm redemption.\n");
    }
    if let Some(id) = &report.request_id {
        text.push_str(&format!("Request ID: {}\n", terminal(id)));
    }
    if report.outcome_unknown {
        text.push_str(
            "UNCERTAIN OUTCOME: a banked reset may have been consumed. Do not start a new request.\n",
        );
        if let Some(id) = &report.request_id {
            text.push_str(&format!(
                "Reconcile/retry only the SAME request ID: llm-proxy accounts reset-quota {} {} --yes --retry {}\n",
                terminal(&report.provider),
                terminal(&report.account_id),
                terminal(id),
            ));
        }
        text.push_str("Provider idempotency retention is not guaranteed; there is no automatic mutation retry.\n");
    }
    if let Some(outcome) = &report.outcome {
        let outcome = match outcome {
            ResetOutcome::Reset { windows_reset } => {
                format!("reset (windows_reset={windows_reset})")
            }
            ResetOutcome::NothingToReset => "nothing_to_reset".into(),
            ResetOutcome::NoCredit => "no_credit".into(),
            ResetOutcome::AlreadyRedeemed => "already_redeemed".into(),
        };
        text.push_str(&format!("Confirmed outcome: {outcome}\n"));
    }
    if !report.preview {
        text.push_str(&format!(
            "Reconciled with account state: {}\n",
            if report.reconciled { "yes" } else { "no" },
        ));
    }
    if let Some(error) = report.error {
        text.push_str(&format!("Reset/reconciliation error: {error}\n"));
    }
    if let Some(error) = report.refresh_error {
        text.push_str(&format!("Follow-up refresh FAILED: {error}\n"));
    }
    text
}

// Preserve the original envelope and account fields, not additions to persistence structs.
#[derive(Serialize)]
struct LegacyRegistry<'a> {
    version: u32,
    active: &'a BTreeMap<String, String>,
    accounts: Vec<LegacyAccount<'a>>,
    operation_sequence: u64,
    identity_operations: &'a BTreeMap<String, u64>,
}

#[derive(Serialize)]
struct LegacyAccount<'a> {
    provider: &'a str,
    id: &'a str,
    name: &'a str,
    subject: &'a str,
    workspace: &'a str,
    generation: &'a str,
    status: &'a AccountStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<&'a serde_json::Value>,
}

pub(super) fn legacy_json(
    version: u32,
    active: &BTreeMap<String, String>,
    accounts: &[AccountSnapshot],
    operation_sequence: u64,
    identity_operations: &BTreeMap<String, u64>,
) -> serde_json::Result<String> {
    let accounts = accounts
        .iter()
        .map(|account| LegacyAccount {
            provider: &account.provider,
            id: &account.id,
            name: &account.name,
            subject: &account.subject,
            workspace: &account.workspace,
            generation: &account.generation,
            status: &account.status,
            usage: account.usage.as_ref(),
        })
        .collect();
    serde_json::to_string_pretty(&LegacyRegistry {
        version,
        active,
        accounts,
        operation_sequence,
        identity_operations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::account_usage::UsageError;

    #[test]
    fn terminal_labels_are_bounded_and_cannot_emit_controls() {
        let text = terminal(&format!("\x1b[2J\r\n\t\u{202e}{}", "a".repeat(500)));
        assert!(!text.chars().any(char::is_control));
        assert!(!text.contains('\u{202e}'));
        assert_eq!(text.chars().count(), 163);
    }

    #[test]
    fn metrics_distinguish_known_zero_unknown_and_unsupported() {
        assert_eq!(metric(&Metric::Known(0)), "0");
        assert_eq!(metric(&Metric::<u64>::Unknown), "unknown");
        assert_eq!(metric(&Metric::<u64>::Unsupported), "unsupported");
    }

    #[test]
    fn preview_explains_confirmation_without_claiming_a_reset_outcome() {
        let text = reset_table(&ResetReport {
            provider: "codex".into(),
            account_id: "account".into(),
            request_id: None,
            preview: true,
            available: Metric::Known(2),
            outcome: None,
            outcome_unknown: false,
            error: None,
            refresh_error: None,
            reconciled: false,
        });
        assert!(text.contains("PREVIEW ONLY: no reset requested"));
        assert!(text.contains("Available banked resets: 2"));
        assert!(text.contains("not a credit purchase or a scheduled quota reset"));
        assert!(!text.contains("Confirmed outcome"));
    }

    #[test]
    fn confirmed_reset_prints_exact_outcome_request_and_follow_up_failure() {
        let text = reset_table(&ResetReport {
            provider: "codex".into(),
            account_id: "account".into(),
            request_id: Some("request".into()),
            preview: false,
            available: Metric::Unknown,
            outcome: Some(ResetOutcome::Reset { windows_reset: 2 }),
            outcome_unknown: false,
            error: Some(UsageError::AccountChanged),
            refresh_error: Some(UsageError::Transport),
            reconciled: false,
        });
        assert!(text.contains("Confirmed outcome: reset (windows_reset=2)"));
        assert!(text.contains("Request ID: request"));
        assert!(text.contains("Reset/reconciliation error"));
        assert!(text.contains("Follow-up refresh FAILED"));
        assert!(!text.contains("UNCERTAIN OUTCOME"));
    }

    #[test]
    fn uncertain_reset_names_the_same_request_and_never_claims_no_consumption() {
        let text = reset_table(&ResetReport {
            provider: "codex".into(),
            account_id: "account".into(),
            request_id: Some("request".into()),
            preview: false,
            available: Metric::Unknown,
            outcome: None,
            outcome_unknown: true,
            error: Some(UsageError::Transport),
            refresh_error: None,
            reconciled: false,
        });
        assert!(text.contains("UNCERTAIN OUTCOME"));
        assert!(text.contains("may have been consumed"));
        assert!(text.contains("--yes --retry request"));
        assert!(text.contains("idempotency retention is not guaranteed"));
        assert!(!text.contains("no reset requested"));
    }
}
