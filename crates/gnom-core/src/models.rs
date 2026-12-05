use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::types::{
    CheckpointStatus, CloudAccountId, CloudProvider, CostSliceType, CostSourceType, CurrencyCode,
    IngestionRunId, IngestionRunKind, IngestionRunStatus, JobId, JobStatus, PermissionTier,
    ReconciliationStatus, Role, SyncStatus, TenantId, UserId,
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Tenant {
    pub id: TenantId,
    pub slug: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct User {
    pub id: UserId,
    pub oidc_subject: String,
    pub email: String,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TenantMembership {
    pub tenant_id: TenantId,
    pub tenant_slug: String,
    pub tenant_name: String,
    pub user_id: UserId,
    pub role: Role,
}

/// Connected cloud account metadata. Never holds long-term cloud access keys.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CloudAccount {
    pub id: CloudAccountId,
    pub tenant_id: TenantId,
    pub provider: CloudProvider,
    pub display_name: String,
    pub external_account_id: String,
    pub role_arn: String,
    /// Only populated internally; omitted from general serialization when masked.
    #[serde(skip_serializing)]
    pub external_id: String,
    pub permission_tier: PermissionTier,
    pub has_organizations_access: bool,
    pub export_config: Value,
    pub sync_status: SyncStatus,
    pub last_error: Option<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LinkedAccount {
    pub tenant_id: TenantId,
    pub cloud_account_id: CloudAccountId,
    pub sub_account_id: String,
    pub account_name: String,
    pub account_email: Option<String>,
    pub status: String,
    pub discovered_at: DateTime<Utc>,
}

/// FOCUS 1.2 aligned canonical daily billing fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CostDailyFact {
    pub tenant_id: TenantId,
    pub cloud_account_id: CloudAccountId,
    pub provider: CloudProvider,
    pub source_type: CostSourceType,
    pub slice_type: CostSliceType,
    pub usage_date: NaiveDate,
    pub sub_account_id: String,
    pub service_category: String,
    pub service_name: String,
    pub region_id: String,
    pub charge_category: String,
    pub currency_code: CurrencyCode,
    #[schema(value_type = String)]
    pub billed_cost: Decimal,
    #[schema(value_type = String)]
    pub effective_cost: Decimal,
    #[schema(value_type = Option<String>)]
    pub list_cost: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub usage_quantity: Option<Decimal>,
    pub provider_metadata: Value,
    pub ingestion_run_id: IngestionRunId,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IngestionRun {
    pub id: IngestionRunId,
    pub tenant_id: TenantId,
    pub cloud_account_id: CloudAccountId,
    pub source_type: CostSourceType,
    pub run_kind: IngestionRunKind,
    pub window_start: NaiveDate,
    pub window_end: NaiveDate,
    pub manifest_etag: Option<String>,
    pub status: IngestionRunStatus,
    pub reconciliation_status: ReconciliationStatus,
    pub reconciliation_details: Option<Value>,
    pub rows_processed: i64,
    pub error_message: Option<String>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct IngestionCheckpoint {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub ingestion_run_id: IngestionRunId,
    pub cloud_account_id: CloudAccountId,
    pub window_start: NaiveDate,
    pub window_end: NaiveDate,
    pub slice_type: CostSliceType,
    pub status: CheckpointStatus,
    pub rows_written: i64,
    pub committed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobRecord {
    pub id: JobId,
    pub tenant_id: TenantId,
    pub job_type: String,
    pub dedupe_key: Option<String>,
    pub payload: Value,
    pub traceparent: Option<String>,
    pub status: JobStatus,
    pub attempts: i32,
    pub max_attempts: i32,
    pub run_after: DateTime<Utc>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub locked_by: Option<String>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AuditLogEntry {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub actor_user_id: Option<UserId>,
    pub action: String,
    pub resource_type: String,
    pub resource_id: Option<String>,
    pub metadata: Value,
    pub request_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PermissionProbeResult {
    pub caller_arn: String,
    pub aws_account_id: String,
    pub has_cost_explorer: bool,
    pub has_organizations: bool,
    pub warnings: Vec<String>,
}

/// Detailed intra-source reconciliation report for a synced billing window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReconciliationResult {
    pub window_start: NaiveDate,
    pub window_end: NaiveDate,
    pub currency_code: Option<CurrencyCode>,
    #[schema(value_type = Option<String>)]
    pub org_total_billed: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub account_service_billed: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub service_region_billed: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub charge_category_billed: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub org_total_effective: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub account_service_effective: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub service_region_effective: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub charge_category_effective: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub max_abs_variance: Option<Decimal>,
    #[schema(value_type = String)]
    pub tolerance: Decimal,
    pub status: ReconciliationStatus,
    pub reasons: Vec<String>,
}
