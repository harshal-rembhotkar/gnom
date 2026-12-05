use std::str::FromStr;
use std::sync::Arc;

use aws_sdk_costexplorer::types::{
    DateInterval, Granularity, GroupDefinition, GroupDefinitionType,
};
use chrono::NaiveDate;
use gnom_core::traits::{BillingSource, BoxFuture};
use gnom_core::{
    CloudAccount, CloudProvider, CostDailyFact, CostSliceType, CostSourceType, CurrencyCode,
    DomainError, IngestionRunId,
};
use rust_decimal::Decimal;
use serde_json::json;

use crate::credentials::{AwsClientFactory, classify_aws_error};

#[derive(Clone, Debug)]
pub struct AwsCostExplorerSource {
    factory: Arc<AwsClientFactory>,
}

impl AwsCostExplorerSource {
    pub fn new(factory: Arc<AwsClientFactory>) -> Self {
        Self { factory }
    }

    fn group_definitions(slice_type: CostSliceType) -> Result<Vec<GroupDefinition>, DomainError> {
        let mk = |key: &str| {
            GroupDefinition::builder()
                .r#type(GroupDefinitionType::Dimension)
                .key(key)
                .build()
        };
        match slice_type {
            CostSliceType::AccountService => Ok(vec![mk("LINKED_ACCOUNT"), mk("SERVICE")]),
            CostSliceType::ServiceRegion => Ok(vec![mk("SERVICE"), mk("REGION")]),
            CostSliceType::ChargeCategory => Ok(vec![mk("RECORD_TYPE")]),
            CostSliceType::OrgTotal => Ok(Vec::new()),
            CostSliceType::FullLineItem => Err(DomainError::validation(
                "full_line_item requires Milestone 2 FOCUS 1.2 / CUR 2.0 ingestion",
            )),
        }
    }

    fn normalize_charge_category(aws_record_type: &str) -> String {
        match aws_record_type {
            "Usage" => "Usage",
            "Tax" => "Tax",
            "Credit" => "Credit",
            "Refund" => "Refund",
            "Discount"
            | "BundledDiscount"
            | "EnterpriseDiscountProgramDiscount"
            | "PrivateRateDiscount"
            | "SavingsPlanNegation"
            | "RIFee" => "Discount",
            "Fee" | "SavingsPlanUpfrontFee" | "SavingsPlanRecurringFee" | "Support" => "Purchase",
            other if !other.is_empty() => other,
            _ => "Usage",
        }
        .to_owned()
    }

    fn parse_decimal(raw: Option<&str>, field: &str) -> Result<Decimal, DomainError> {
        let text = raw.unwrap_or("0").trim();
        Decimal::from_str(text).map_err(|e| {
            DomainError::ExternalService(format!(
                "invalid decimal value '{text}' in Cost Explorer field {field}: {e}"
            ))
        })
    }

    fn parse_currency(raw: Option<&str>) -> Result<CurrencyCode, DomainError> {
        CurrencyCode::new(raw.unwrap_or("USD"))
    }
}

impl BillingSource for AwsCostExplorerSource {
    fn fetch_daily_slice<'a>(
        &'a self,
        account: &'a CloudAccount,
        ingestion_run_id: IngestionRunId,
        window_start: NaiveDate,
        window_end: NaiveDate,
        slice_type: CostSliceType,
        quota_guard: &'a mut (dyn FnMut() -> BoxFuture<'a, Result<(), DomainError>> + Send),
    ) -> BoxFuture<'a, Result<Vec<CostDailyFact>, DomainError>> {
        Box::pin(async move {
            let client = self
                .factory
                .cost_explorer_client(&account.role_arn, &account.external_id)
                .await?;

            let group_defs = Self::group_definitions(slice_type)?;
            let time_period = DateInterval::builder()
                .start(window_start.format("%Y-%m-%d").to_string())
                .end(window_end.format("%Y-%m-%d").to_string())
                .build()
                .map_err(|e| DomainError::Internal(format!("invalid date interval: {e}")))?;

            let mut facts = Vec::new();
            let mut next_page_token: Option<String> = None;

            loop {
                // Enforce atomic per-account PostgreSQL quota BEFORE every $0.01 CE API page call.
                quota_guard().await?;
                metrics::counter!(
                    "gnom_aws_ce_requests_total",
                    "tenant_id" => account.tenant_id.to_string(),
                    "slice_type" => slice_type.as_str().to_owned()
                )
                .increment(1);

                let mut req = client
                    .get_cost_and_usage()
                    .time_period(time_period.clone())
                    .granularity(Granularity::Daily)
                    .metrics("UnblendedCost")
                    .metrics("AmortizedCost");

                for gd in &group_defs {
                    req = req.group_by(gd.clone());
                }
                if let Some(ref token) = next_page_token {
                    req = req.next_page_token(token);
                }

                let resp = req
                    .send()
                    .await
                    .map_err(|e| classify_aws_error("ce:GetCostAndUsage", &format!("{e:?}")))?;

                for result_by_time in resp.results_by_time() {
                    let start_str = result_by_time
                        .time_period()
                        .map(|tp| tp.start())
                        .ok_or_else(|| {
                            DomainError::ExternalService(
                                "Cost Explorer response missing time_period.start".to_owned(),
                            )
                        })?;
                    let usage_date =
                        NaiveDate::parse_from_str(start_str, "%Y-%m-%d").map_err(|e| {
                            DomainError::ExternalService(format!(
                                "invalid Cost Explorer date '{start_str}': {e}"
                            ))
                        })?;

                    if slice_type == CostSliceType::OrgTotal {
                        if let Some(total_map) = result_by_time.total() {
                            let unblended = total_map.get("UnblendedCost");
                            let amortized = total_map.get("AmortizedCost");
                            let billed_cost = Self::parse_decimal(
                                unblended.and_then(|m| m.amount()),
                                "UnblendedCost",
                            )?;
                            let effective_cost = Self::parse_decimal(
                                amortized.and_then(|m| m.amount()),
                                "AmortizedCost",
                            )?;
                            let currency_code =
                                Self::parse_currency(unblended.and_then(|m| m.unit()))?;

                            facts.push(CostDailyFact {
                                tenant_id: account.tenant_id,
                                cloud_account_id: account.id,
                                provider: CloudProvider::Aws,
                                source_type: CostSourceType::AwsCostExplorer,
                                slice_type,
                                usage_date,
                                sub_account_id: String::new(),
                                service_category: String::new(),
                                service_name: String::new(),
                                region_id: String::new(),
                                charge_category: String::new(),
                                currency_code,
                                billed_cost,
                                effective_cost,
                                list_cost: None,
                                usage_quantity: None,
                                provider_metadata: json!({"estimated": result_by_time.estimated()}),
                                ingestion_run_id,
                            });
                        }
                        continue;
                    }

                    for group in result_by_time.groups() {
                        let keys = group.keys();
                        let (sub_account_id, service_name, region_id, charge_category) =
                            match slice_type {
                                CostSliceType::AccountService => (
                                    keys.first().cloned().unwrap_or_default(),
                                    keys.get(1).cloned().unwrap_or_default(),
                                    String::new(),
                                    String::new(),
                                ),
                                CostSliceType::ServiceRegion => (
                                    String::new(),
                                    keys.first().cloned().unwrap_or_default(),
                                    keys.get(1).cloned().unwrap_or_default(),
                                    String::new(),
                                ),
                                CostSliceType::ChargeCategory => (
                                    String::new(),
                                    String::new(),
                                    String::new(),
                                    Self::normalize_charge_category(
                                        keys.first().map(String::as_str).unwrap_or(""),
                                    ),
                                ),
                                CostSliceType::OrgTotal | CostSliceType::FullLineItem => {
                                    (String::new(), String::new(), String::new(), String::new())
                                }
                            };

                        let metrics_map = group.metrics();
                        let unblended = metrics_map.and_then(|m| m.get("UnblendedCost"));
                        let amortized = metrics_map.and_then(|m| m.get("AmortizedCost"));
                        let billed_cost = Self::parse_decimal(
                            unblended.and_then(|m| m.amount()),
                            "UnblendedCost",
                        )?;
                        let effective_cost = Self::parse_decimal(
                            amortized.and_then(|m| m.amount()),
                            "AmortizedCost",
                        )?;
                        let currency_code = Self::parse_currency(unblended.and_then(|m| m.unit()))?;

                        facts.push(CostDailyFact {
                            tenant_id: account.tenant_id,
                            cloud_account_id: account.id,
                            provider: CloudProvider::Aws,
                            source_type: CostSourceType::AwsCostExplorer,
                            slice_type,
                            usage_date,
                            sub_account_id,
                            service_category: String::new(),
                            service_name,
                            region_id,
                            charge_category,
                            currency_code,
                            billed_cost,
                            effective_cost,
                            list_cost: None,
                            usage_quantity: None,
                            provider_metadata: json!({
                                "estimated": result_by_time.estimated(),
                                "raw_keys": keys,
                            }),
                            ingestion_run_id,
                        });
                    }
                }

                next_page_token = resp.next_page_token().map(ToOwned::to_owned);
                if next_page_token.is_none() {
                    break;
                }
            }

            Ok(facts)
        })
    }
}
