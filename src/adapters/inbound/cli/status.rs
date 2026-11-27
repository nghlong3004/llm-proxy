//! Vietnamese account status for terminal readers.
use super::usage::terminal;
use crate::domain::{
    account::AccountStatus,
    account_usage::{AccountUsageView, Metric, StatusReport, UsageError, UsageSource, UsageWindow},
};
use std::collections::BTreeMap;

const MAX_WINDOWS: usize = 64;
const DAY: u64 = 86_400;

pub(super) fn table(report: &StatusReport, refresh: bool, now: u64) -> String {
    if report.accounts.is_empty() {
        return "Không có account nào phù hợp. Xem cách thêm bằng llm-proxy accounts add --help.\n"
            .into();
    }

    let mut providers: BTreeMap<&str, Vec<&AccountUsageView>> = BTreeMap::new();
    for account in &report.accounts {
        providers
            .entry(&account.provider)
            .or_default()
            .push(account);
    }

    let mut text = String::new();
    for (provider, mut accounts) in providers {
        if !text.is_empty() {
            text.push('\n');
        }
        let heading = match provider {
            "claude-web" => "CLAUDE WEB".into(),
            _ => terminal(provider).to_ascii_uppercase(),
        };
        text.push_str(&format!("{heading}\n"));
        accounts.sort_by_key(|account| !account.active);

        for (index, account) in accounts.into_iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            let marker = if account.active { '*' } else { ' ' };
            text.push_str(&format!(
                "  {marker} {} [{}]\n",
                terminal(&account.name),
                account_status(&account.status, now),
            ));
            write_alerts(&mut text, account, refresh);
            write_windows(&mut text, account, now);
            write_credits(&mut text, account);
            write_observation(&mut text, account, refresh, now);
            text.push_str(&format!("    ID {}\n", terminal(&account.id)));
        }
    }
    text
}

fn account_status(status: &AccountStatus, now: u64) -> String {
    match status {
        AccountStatus::Available => "Sẵn sàng".into(),
        AccountStatus::NeedsLogin => "Cần đăng nhập lại".into(),
        AccountStatus::QuotaExhausted { reset_at } if *reset_at <= now => {
            "Đã qua mốc reset, chờ provider xác nhận".into()
        }
        AccountStatus::QuotaExhausted { reset_at } => {
            format!("Hết quota, reset sau {}", duration(reset_at - now))
        }
    }
}

fn write_alerts(text: &mut String, account: &AccountUsageView, refresh: bool) {
    if let Some(id) = &account.pending_reset_id {
        text.push_str(&format!(
            "    Reset chưa rõ kết quả (ID {}). Hãy kiểm tra yêu cầu này trước khi reset tiếp.\n",
            terminal(id),
        ));
    }
    if let Some(error) = account.refresh_error {
        let label = if refresh {
            "Refresh lỗi"
        } else {
            "Lỗi đọc cache"
        };
        text.push_str(&format!("    {label} - {}\n", error_message(error)));
    }
    if let Some(warning) = account.warning {
        text.push_str(&format!("    Cảnh báo - {}\n", error_message(warning)));
    }
    if account.status == AccountStatus::Available
        && account.usage.ordinary_usage_allowed == Some(false)
    {
        text.push_str("    Dữ liệu gần nhất cho thấy quota thường đang bị chặn.\n");
    }
}

fn write_windows(text: &mut String, account: &AccountUsageView, now: u64) {
    let windows = match &account.usage.windows {
        Metric::Unknown => {
            text.push_str("    Quota  Chưa có dữ liệu\n");
            return;
        }
        Metric::Unsupported => {
            text.push_str("    Provider không hỗ trợ xem quota\n");
            return;
        }
        Metric::Known(windows) if windows.is_empty() => {
            text.push_str("    Provider chưa báo khung quota\n");
            return;
        }
        Metric::Known(windows) => windows,
    };
    let mut shown: Vec<_> = windows.iter().take(MAX_WINDOWS).collect();
    shown.sort_by_key(|window| {
        (
            window.scope != account.provider,
            window.duration_seconds.unwrap_or(u64::MAX),
        )
    });
    for window in shown {
        let label = window_label(window);
        let usage = match window.used_percent.filter(|percent| percent.is_finite()) {
            Some(percent) => {
                let value = format!("{percent:.1}");
                let value = value.strip_suffix(".0").unwrap_or(&value);
                format!("Đã dùng {value}%")
            }
            None => "Chưa có tỷ lệ sử dụng".into(),
        };
        let reset = match window.reset_at {
            Some(at) if at > now => format!("Reset sau {}", duration(at - now)),
            Some(_) => "Đã qua mốc reset".into(),
            None => "Chưa có giờ reset".into(),
        };
        text.push_str(&format!("    {label}  {usage}  {reset}\n"));
    }
    if windows.len() > MAX_WINDOWS {
        text.push_str("    Xem các khung quota còn lại bằng --output-format json.\n");
    }
}

fn window_label(window: &UsageWindow) -> String {
    let window_length = match window.duration_seconds {
        Some(seconds) if seconds == 7 * DAY => "tuần".into(),
        Some(seconds) => duration(seconds),
        None => terminal(&window.label),
    };
    if let Some(index) = window.scope.strip_prefix("additional_")
        && let Ok(index) = index.parse::<u64>()
        && let Some(number) = index.checked_add(1)
    {
        if window.duration_seconds.is_some() {
            return format!("Quota bổ sung {number} ({window_length})");
        }
        return format!("Quota bổ sung {number} ({})", terminal(&window.id));
    }
    format!("Quota {window_length}")
}

fn write_credits(text: &mut String, account: &AccountUsageView) {
    match &account.usage.reset_credits {
        Metric::Known(credits) => {
            text.push_str(&format!("    Reset dự trữ  {}", metric(&credits.available)));
            if let Some(expiry) = &credits.earliest_expiry {
                text.push_str(&format!("  Hết hạn gần nhất {}", terminal(expiry)));
            }
            text.push('\n');
        }
        Metric::Unknown => text.push_str("    Reset dự trữ  Chưa có dữ liệu\n"),
        Metric::Unsupported => {}
    }
    match &account.usage.prepaid_credits {
        Metric::Known(credits) => {
            let balance = match (&credits.balance, credits.has_credits) {
                (Metric::Unknown, Some(true)) => "Có credits, chưa rõ số dư".into(),
                (Metric::Unknown, Some(false)) => "Provider báo không có credits".into(),
                _ => metric(&credits.balance),
            };
            text.push_str(&format!("    Credits trả trước  {balance}"));
            if credits.unlimited == Some(true) {
                text.push_str("  Không giới hạn");
            }
            if credits.spend_blocked == Some(true) {
                text.push_str("  Đang bị chặn chi tiêu");
            }
            text.push('\n');
        }
        Metric::Unknown => text.push_str("    Credits trả trước  Chưa có dữ liệu\n"),
        Metric::Unsupported => {}
    }
}

fn write_observation(text: &mut String, account: &AccountUsageView, refresh: bool, now: u64) {
    let source = match account.observation.source {
        UsageSource::Inference => " (từ inference)",
        UsageSource::Live => " (từ lần đọc live)",
        UsageSource::LegacyUnknown => "",
    };
    let age = account
        .observation
        .observed_at
        .and_then(|at| now.checked_sub(at))
        .map(|seconds| format!("{} trước", duration(seconds)));
    if refresh && account.refresh_error.is_none() && account.observation.source == UsageSource::Live
    {
        let age = age.as_deref().unwrap_or("chưa rõ thời điểm");
        text.push_str(&format!("    Refresh thành công  {age}\n"));
    } else if let Some(age) = age {
        text.push_str(&format!("    Cache từ {age}{source}\n"));
    } else if !matches!(account.usage.windows, Metric::Unsupported) {
        text.push_str(&format!("    Cache chưa rõ thời điểm{source}\n"));
    }
}

fn metric(value: &Metric<impl std::fmt::Display>) -> String {
    match value {
        Metric::Known(value) => terminal(&value.to_string()),
        Metric::Unknown => "Chưa có dữ liệu".into(),
        Metric::Unsupported => "Không hỗ trợ".into(),
    }
}

fn duration(mut seconds: u64) -> String {
    let mut parts = Vec::with_capacity(2);
    for (size, label) in [(DAY, "ngày"), (3_600, "giờ"), (60, "phút"), (1, "giây")] {
        if seconds >= size {
            parts.push(format!("{} {label}", seconds / size));
            seconds %= size;
            if parts.len() == 2 {
                break;
            }
        }
    }
    if parts.is_empty() {
        return "0 giây".into();
    }
    parts.join(" ")
}

pub(super) fn error_message(error: UsageError) -> &'static str {
    match error {
        UsageError::Unsupported => "Provider không hỗ trợ thao tác này.",
        UsageError::UnknownProvider => "Provider không hợp lệ. Dùng status để xem mọi account.",
        UsageError::NotFound => "Không tìm thấy account.",
        UsageError::ProviderMismatch => "Account thuộc provider khác.",
        UsageError::Storage => "Không đọc hoặc lưu được trạng thái account.",
        UsageError::Configuration => {
            "Cấu hình dịch vụ account không hợp lệ. Kiểm tra codex_account_endpoint."
        }
        UsageError::AccountChanged => {
            "Account đã bị xoá hoặc phiên đăng nhập đã thay đổi. Chạy lại status."
        }
        UsageError::Authentication => "Cần đăng nhập lại.",
        UsageError::Transport => "Hết thời gian chờ hoặc không kết nối được dịch vụ account.",
        UsageError::Upstream => "Dịch vụ account từ chối yêu cầu hoặc đang gián đoạn.",
        UsageError::Protocol => "Dữ liệu sử dụng không đúng định dạng.",
        UsageError::Busy => "Account đang có một yêu cầu reset quota.",
        UsageError::Capacity => "Số account vượt quá giới hạn của status.",
        UsageError::Interrupted => "Thao tác bị gián đoạn.",
        UsageError::NoResetCredits => "Đã hết lượt reset dự trữ.",
        UsageError::UnknownResetCredits => "Chưa rõ số lượt reset dự trữ. Hãy refresh dữ liệu.",
        UsageError::PendingReset => {
            "Yêu cầu reset trước đó chưa rõ kết quả. Hãy dùng lại ID của yêu cầu đó."
        }
        UsageError::InvalidRetry => {
            "ID retry không khớp với yêu cầu đã lưu cho phiên đăng nhập này."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::account_usage::{PrepaidCredits, ResetCredits, UsageData, UsageObservation};

    fn account(provider: &str, name: &str, active: bool) -> AccountUsageView {
        AccountUsageView {
            id: "account-id".into(),
            name: name.into(),
            provider: provider.into(),
            active,
            status: AccountStatus::Available,
            capabilities: Default::default(),
            usage: UsageData::default(),
            observation: UsageObservation::default(),
            refresh_error: None,
            warning: None,
            pending_reset_id: None,
        }
    }

    fn window(scope: &str, seconds: u64, used: f64, reset: Option<u64>) -> UsageWindow {
        UsageWindow {
            id: format!("{scope}.primary"),
            label: "Quãng thời gian khác".into(),
            scope: scope.into(),
            duration_seconds: Some(seconds),
            used_percent: Some(used),
            reset_at: reset,
        }
    }

    #[test]
    fn prioritizes_active_account_alerts_and_provider_windows() {
        let now = 1_000;
        let mut active = account("codex", "công việc", true);
        active.refresh_error = Some(UsageError::Transport);
        active.pending_reset_id = Some("reset-id".into());
        active.usage = UsageData {
            windows: Metric::Known(vec![
                window("additional_0", 60, 8.5, None),
                window("codex", 7 * DAY, 12.0, Some(now + 4 * DAY + 6 * 3_600)),
                window("codex", 5 * 3_600, 32.0, Some(now + 2 * 3_600 + 15 * 60)),
            ]),
            prepaid_credits: Metric::Known(PrepaidCredits {
                balance: Metric::Known("0".into()),
                spend_blocked: Some(true),
                ..PrepaidCredits::default()
            }),
            reset_credits: Metric::Known(ResetCredits {
                available: Metric::Known(2),
                earliest_expiry: Some("2027-01-01T00:00:00Z".into()),
            }),
            ordinary_usage_allowed: None,
        };
        active.observation = UsageObservation {
            observed_at: Some(now - 180),
            source: UsageSource::Inference,
        };
        let mut backup = account("codex", "dự phòng", false);
        backup.status = AccountStatus::NeedsLogin;
        let text = table(
            &StatusReport {
                accounts: vec![backup, active],
                has_errors: true,
            },
            true,
            now,
        );
        let mut remaining = text.as_str();
        for line in [
            "CODEX",
            "* công việc [Sẵn sàng]",
            "Reset chưa rõ kết quả (ID reset-id)",
            "Refresh lỗi",
            "Quota 5 giờ  Đã dùng 32%  Reset sau 2 giờ 15 phút",
            "Quota tuần  Đã dùng 12%  Reset sau 4 ngày 6 giờ",
            "Quota bổ sung 1 (1 phút)  Đã dùng 8.5%  Chưa có giờ reset",
            "Reset dự trữ  2  Hết hạn gần nhất 2027-01-01T00:00:00Z",
            "Credits trả trước  0  Đang bị chặn chi tiêu",
            "Cache từ 3 phút trước (từ inference)",
            "ID account-id",
            "dự phòng [Cần đăng nhập lại]",
        ] {
            remaining = remaining
                .split_once(line)
                .unwrap_or_else(|| panic!("Missing or misplaced {line:?} in:\n{text}"))
                .1;
        }
    }

    #[test]
    fn distinguishes_unsupported_unknown_and_nonweekly_windows() {
        let mut claude = account("claude-web", "cá nhân", true);
        claude.usage = UsageData::unsupported();
        let mut codex = account("codex", "công việc", true);
        codex.usage.windows = Metric::Known(vec![window("codex", 30 * DAY, 0.0, Some(10))]);
        codex.status = AccountStatus::QuotaExhausted { reset_at: 10 };
        let text = table(
            &StatusReport {
                accounts: vec![codex, claude, account("agy", "khác", true)],
                has_errors: false,
            },
            false,
            100,
        );
        assert!(
            text.contains(
                "CLAUDE WEB\n  * cá nhân [Sẵn sàng]\n    Provider không hỗ trợ xem quota"
            )
        );
        assert!(text.contains("Quota  Chưa có dữ liệu"));
        assert!(text.contains("Quota 30 ngày  Đã dùng 0%  Đã qua mốc reset"));
        assert!(text.contains("chờ provider xác nhận"));
        assert!(!text.contains("Quota tuần"));
    }
}
