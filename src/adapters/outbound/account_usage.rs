use crate::{
    domain::account_usage::{UsageCapabilities, UsageData, UsageError},
    ports::account_usage::AccountUsageProvider,
};
use serde_json::Value;

/// Retains status support for an account type with no telemetry or quota-reset contract.
pub(crate) struct UnsupportedAccountUsage(pub(crate) &'static str);

impl AccountUsageProvider for UnsupportedAccountUsage {
    fn name(&self) -> &'static str {
        self.0
    }

    fn capabilities(&self) -> UsageCapabilities {
        UsageCapabilities::default()
    }

    fn empty_usage(&self) -> UsageData {
        UsageData::unsupported()
    }

    fn decode_cached(&self, _snapshot: &Value) -> Result<UsageData, UsageError> {
        Ok(UsageData::unsupported())
    }
}
