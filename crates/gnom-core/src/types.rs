use std::fmt;
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::DomainError;

macro_rules! define_id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
        #[serde(transparent)]
        pub struct $name(pub Uuid);

        impl $name {
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            pub fn into_inner(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl From<Uuid> for $name {
            fn from(value: Uuid) -> Self {
                Self(value)
            }
        }

        impl From<$name> for Uuid {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

define_id!(TenantId, "Unique tenant / organization identifier.");
define_id!(UserId, "Unique internal user identifier.");
define_id!(CloudAccountId, "Unique connected cloud account identifier.");
define_id!(IngestionRunId, "Unique billing ingestion run identifier.");
define_id!(JobId, "Unique background job identifier.");

/// Organization-scoped RBAC role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Viewer,
    Engineer,
    FinopsAdmin,
    OrgAdmin,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Engineer => "engineer",
            Self::FinopsAdmin => "finops_admin",
            Self::OrgAdmin => "org_admin",
        }
    }

    pub fn can_read_costs(&self) -> bool {
        true
    }

    pub fn can_trigger_sync(&self) -> bool {
        matches!(self, Self::Engineer | Self::FinopsAdmin | Self::OrgAdmin)
    }

    pub fn can_manage_accounts(&self) -> bool {
        matches!(self, Self::FinopsAdmin | Self::OrgAdmin)
    }

    pub fn can_replay_dlq(&self) -> bool {
        matches!(self, Self::FinopsAdmin | Self::OrgAdmin)
    }

    pub fn can_manage_org(&self) -> bool {
        matches!(self, Self::OrgAdmin)
    }
}

impl FromStr for Role {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "viewer" => Ok(Self::Viewer),
            "engineer" => Ok(Self::Engineer),
            "finops_admin" => Ok(Self::FinopsAdmin),
            "org_admin" => Ok(Self::OrgAdmin),
            other => Err(DomainError::validation(format!("invalid role: {other}"))),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Supported cloud providers (AWS in M1; schema & traits ready for GCP/Azure).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloudProvider {
    Aws,
    Gcp,
    Azure,
}

impl CloudProvider {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Aws => "aws",
            Self::Gcp => "gcp",
            Self::Azure => "azure",
        }
    }
}

impl FromStr for CloudProvider {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "aws" => Ok(Self::Aws),
            "gcp" => Ok(Self::Gcp),
            "azure" => Ok(Self::Azure),
            other => Err(DomainError::validation(format!(
                "unsupported cloud provider: {other}"
            ))),
        }
    }
}

/// Explicit cost basis selector. Never silently conflated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum CostBasis {
    /// Cash / unblended cost (`billed_cost` in FOCUS 1.2).
    Unblended,
    /// Amortized cost (`effective_cost` in FOCUS 1.2).
    #[default]
    Amortized,
    /// Net amortized cost after enterprise discounts (M2+).
    NetAmortized,
    /// Public list cost (M2+).
    List,
}

impl CostBasis {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unblended => "unblended",
            Self::Amortized => "amortized",
            Self::NetAmortized => "net_amortized",
            Self::List => "list",
        }
    }
}

impl FromStr for CostBasis {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "unblended" | "billed" => Ok(Self::Unblended),
            "amortized" | "effective" => Ok(Self::Amortized),
            "net_amortized" | "net_effective" => Ok(Self::NetAmortized),
            "list" => Ok(Self::List),
            other => Err(DomainError::validation(format!(
                "invalid cost_basis: {other}"
            ))),
        }
    }
}

/// Billing ingestion source format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostSourceType {
    AwsCostExplorer,
    AwsFocus12,
    AwsCur20,
}

impl CostSourceType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AwsCostExplorer => "aws_cost_explorer",
            Self::AwsFocus12 => "aws_focus_1_2",
            Self::AwsCur20 => "aws_cur_2_0",
        }
    }
}

impl FromStr for CostSourceType {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "aws_cost_explorer" => Ok(Self::AwsCostExplorer),
            "aws_focus_1_2" => Ok(Self::AwsFocus12),
            "aws_cur_2_0" => Ok(Self::AwsCur20),
            other => Err(DomainError::validation(format!(
                "invalid source_type: {other}"
            ))),
        }
    }
}

/// Discriminator preventing double-counting across Cost Explorer's 2-dimension slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CostSliceType {
    AccountService,
    ServiceRegion,
    ChargeCategory,
    OrgTotal,
    FullLineItem,
}

impl CostSliceType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AccountService => "account_service",
            Self::ServiceRegion => "service_region",
            Self::ChargeCategory => "charge_category",
            Self::OrgTotal => "org_total",
            Self::FullLineItem => "full_line_item",
        }
    }

    /// All four Cost Explorer slices required for M1 intra-source reconciliation.
    pub fn m1_required_slices() -> [Self; 4] {
        [
            Self::OrgTotal,
            Self::AccountService,
            Self::ServiceRegion,
            Self::ChargeCategory,
        ]
    }
}

impl FromStr for CostSliceType {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "account_service" => Ok(Self::AccountService),
            "service_region" => Ok(Self::ServiceRegion),
            "charge_category" => Ok(Self::ChargeCategory),
            "org_total" => Ok(Self::OrgTotal),
            "full_line_item" => Ok(Self::FullLineItem),
            other => Err(DomainError::validation(format!(
                "invalid slice_type: {other}"
            ))),
        }
    }
}

/// Validated ISO 4217 three-letter currency code (e.g., `USD`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(try_from = "String", into = "String")]
pub struct CurrencyCode(String);

impl CurrencyCode {
    pub fn new(code: impl Into<String>) -> Result<Self, DomainError> {
        let code = code.into().trim().to_ascii_uppercase();
        if code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) {
            Ok(Self(code))
        } else {
            Err(DomainError::validation(format!(
                "invalid ISO 4217 currency code: '{code}'"
            )))
        }
    }

    pub fn usd() -> Self {
        Self("USD".to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CurrencyCode {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<CurrencyCode> for String {
    fn from(value: CurrencyCode) -> Self {
        value.0
    }
}

impl fmt::Display for CurrencyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Exact fixed-point monetary amount with mandatory currency enforcement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Money {
    #[schema(value_type = String, example = "1245.6700")]
    pub amount: Decimal,
    pub currency: CurrencyCode,
}

impl Money {
    pub fn new(amount: Decimal, currency: CurrencyCode) -> Self {
        Self { amount, currency }
    }

    pub fn zero(currency: CurrencyCode) -> Self {
        Self {
            amount: Decimal::ZERO,
            currency,
        }
    }

    /// Adds two monetary values, failing loudly if currencies differ.
    pub fn checked_add(&self, other: &Self) -> Result<Self, DomainError> {
        if self.currency != other.currency {
            return Err(DomainError::CurrencyMismatch {
                left: self.currency.as_str().to_owned(),
                right: other.currency.as_str().to_owned(),
            });
        }
        let sum = self
            .amount
            .checked_add(other.amount)
            .ok_or_else(|| DomainError::Internal("decimal overflow during addition".to_owned()))?;
        Ok(Self {
            amount: sum,
            currency: self.currency.clone(),
        })
    }

    /// Sums a slice of monetary values, refusing to combine mixed currencies.
    pub fn try_sum(items: &[Self]) -> Result<Option<Self>, DomainError> {
        let Some((first, rest)) = items.split_first() else {
            return Ok(None);
        };
        let mut acc = first.clone();
        for item in rest {
            acc = acc.checked_add(item)?;
        }
        Ok(Some(acc))
    }
}

/// AWS least-privilege IAM permission tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionTier {
    Tier0BillingRo,
    Tier1DataExportsRo,
    Tier2ResourceIntelligenceRo,
    Tier3ExecutionOptIn,
}

impl PermissionTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tier0BillingRo => "tier0_billing_ro",
            Self::Tier1DataExportsRo => "tier1_data_exports_ro",
            Self::Tier2ResourceIntelligenceRo => "tier2_resource_intelligence_ro",
            Self::Tier3ExecutionOptIn => "tier3_execution_opt_in",
        }
    }
}

impl FromStr for PermissionTier {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "tier0_billing_ro" => Ok(Self::Tier0BillingRo),
            "tier1_data_exports_ro" => Ok(Self::Tier1DataExportsRo),
            "tier2_resource_intelligence_ro" => Ok(Self::Tier2ResourceIntelligenceRo),
            "tier3_execution_opt_in" => Ok(Self::Tier3ExecutionOptIn),
            other => Err(DomainError::validation(format!(
                "invalid permission_tier: {other}"
            ))),
        }
    }
}

/// Account connection & synchronization lifecycle status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    Pending,
    Syncing,
    Healthy,
    Degraded,
    AuthError,
}

impl SyncStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Syncing => "syncing",
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::AuthError => "auth_error",
        }
    }
}

impl FromStr for SyncStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "syncing" => Ok(Self::Syncing),
            "healthy" => Ok(Self::Healthy),
            "degraded" => Ok(Self::Degraded),
            "auth_error" => Ok(Self::AuthError),
            other => Err(DomainError::validation(format!(
                "invalid sync_status: {other}"
            ))),
        }
    }
}

/// Financial reconciliation status. `Verified` is set ONLY when all checks pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReconciliationStatus {
    Pending,
    Verified,
    Mismatch,
    Incomplete,
}

impl ReconciliationStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Verified => "verified",
            Self::Mismatch => "mismatch",
            Self::Incomplete => "incomplete",
        }
    }
}

impl FromStr for ReconciliationStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "verified" => Ok(Self::Verified),
            "mismatch" => Ok(Self::Mismatch),
            "incomplete" => Ok(Self::Incomplete),
            other => Err(DomainError::validation(format!(
                "invalid reconciliation_status: {other}"
            ))),
        }
    }
}

/// Durable background job lifecycle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    DeadLetter,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::DeadLetter => "dead_letter",
        }
    }
}

impl FromStr for JobStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "dead_letter" => Ok(Self::DeadLetter),
            other => Err(DomainError::validation(format!(
                "invalid job_status: {other}"
            ))),
        }
    }
}

/// Ingestion run execution kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IngestionRunKind {
    Backfill,
    Incremental,
    Restatement,
}

impl IngestionRunKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Backfill => "backfill",
            Self::Incremental => "incremental",
            Self::Restatement => "restatement",
        }
    }
}

impl FromStr for IngestionRunKind {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "backfill" => Ok(Self::Backfill),
            "incremental" => Ok(Self::Incremental),
            "restatement" => Ok(Self::Restatement),
            other => Err(DomainError::validation(format!(
                "invalid run_kind: {other}"
            ))),
        }
    }
}

/// Ingestion run status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IngestionRunStatus {
    Running,
    Completed,
    Failed,
}

impl IngestionRunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for IngestionRunStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            other => Err(DomainError::validation(format!(
                "invalid ingestion_run_status: {other}"
            ))),
        }
    }
}

/// Window checkpoint commit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointStatus {
    Pending,
    Committed,
    Failed,
}

impl CheckpointStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Committed => "committed",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for CheckpointStatus {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "committed" => Ok(Self::Committed),
            "failed" => Ok(Self::Failed),
            other => Err(DomainError::validation(format!(
                "invalid checkpoint_status: {other}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn money_rejects_mixed_currencies() {
        let usd = Money::new(Decimal::new(1000, 2), CurrencyCode::usd());
        let eur = Money::new(
            Decimal::new(500, 2),
            CurrencyCode::new("EUR").expect("valid EUR"),
        );

        let err = usd.checked_add(&eur).expect_err("must reject mixed");
        assert!(matches!(
            err,
            DomainError::CurrencyMismatch { ref left, ref right } if left == "USD" && right == "EUR"
        ));

        let sum_err = Money::try_sum(&[usd, eur]).expect_err("try_sum must reject mixed");
        assert!(matches!(sum_err, DomainError::CurrencyMismatch { .. }));
    }

    #[test]
    fn money_adds_exact_decimals() {
        let a = Money::new(
            Decimal::from_str("0.10000033").expect("d"),
            CurrencyCode::usd(),
        );
        let b = Money::new(
            Decimal::from_str("0.20000067").expect("d"),
            CurrencyCode::usd(),
        );
        let sum = a.checked_add(&b).expect("same currency");
        assert_eq!(sum.amount.to_string(), "0.30000100");
    }

    #[test]
    fn rbac_role_capabilities() {
        assert!(Role::Viewer.can_read_costs());
        assert!(!Role::Viewer.can_trigger_sync());
        assert!(!Role::Viewer.can_manage_accounts());

        assert!(Role::Engineer.can_trigger_sync());
        assert!(!Role::Engineer.can_manage_accounts());
        assert!(!Role::Engineer.can_replay_dlq());

        assert!(Role::FinopsAdmin.can_manage_accounts());
        assert!(Role::FinopsAdmin.can_replay_dlq());
        assert!(!Role::FinopsAdmin.can_manage_org());

        assert!(Role::OrgAdmin.can_manage_org());
        assert!(Role::OrgAdmin.can_manage_accounts());
    }
}
