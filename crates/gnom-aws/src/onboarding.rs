use std::sync::Arc;

use aws_sdk_costexplorer::types::{DateInterval, Dimension};
use chrono::{Duration, Utc};
use gnom_core::traits::{AccountVerifier, BoxFuture};
use gnom_core::{CloudAccount, DomainError, LinkedAccount, PermissionProbeResult};

use crate::credentials::{AwsClientFactory, classify_aws_error};

#[derive(Clone, Debug)]
pub struct AwsAccountVerifier {
    factory: Arc<AwsClientFactory>,
}

impl AwsAccountVerifier {
    pub fn new(factory: Arc<AwsClientFactory>) -> Self {
        Self { factory }
    }

    async fn verify_connection_inner(
        &self,
        role_arn: &str,
        external_id: &str,
    ) -> Result<PermissionProbeResult, DomainError> {
        let sts = self.factory.sts_client(role_arn, external_id).await?;
        let ident = sts
            .get_caller_identity()
            .send()
            .await
            .map_err(|e| classify_aws_error("sts:GetCallerIdentity", &format!("{e:?}")))?;

        let caller_arn = ident.arn().unwrap_or_default().to_owned();
        let aws_account_id = ident.account().unwrap_or_default().to_owned();

        // Lightweight Cost Explorer permission probe using GetDimensionValues (free/minimal).
        let ce = self
            .factory
            .cost_explorer_client(role_arn, external_id)
            .await?;
        let today = Utc::now().date_naive();
        let start = today - Duration::days(7);
        let interval = DateInterval::builder()
            .start(start.format("%Y-%m-%d").to_string())
            .end(today.format("%Y-%m-%d").to_string())
            .build()
            .map_err(|e| DomainError::Internal(format!("date interval build failed: {e}")))?;

        let mut warnings = Vec::new();
        let has_cost_explorer = match ce
            .get_dimension_values()
            .time_period(interval)
            .dimension(Dimension::Service)
            .max_results(1)
            .send()
            .await
        {
            Ok(_) => true,
            Err(e) => {
                let err = classify_aws_error("ce:GetDimensionValues", &format!("{e:?}"));
                if matches!(err, DomainError::AwsAuthFailed(_)) {
                    return Err(err);
                }
                warnings.push(format!("Cost Explorer probe warning: {err}"));
                false
            }
        };

        // Optional AWS Organizations check: standalone accounts lack org access and should still succeed.
        let orgs = self
            .factory
            .organizations_client(role_arn, external_id)
            .await?;
        let has_organizations = match orgs.list_accounts().max_results(1).send().await {
            Ok(_) => true,
            Err(e) => {
                warnings.push(format!(
                    "AWS Organizations access unavailable (treating as standalone account): {e}"
                ));
                false
            }
        };

        Ok(PermissionProbeResult {
            caller_arn,
            aws_account_id,
            has_cost_explorer,
            has_organizations,
            warnings,
        })
    }

    async fn discover_linked_accounts_inner(
        &self,
        account: &CloudAccount,
    ) -> Result<Vec<LinkedAccount>, DomainError> {
        let orgs = self
            .factory
            .organizations_client(&account.role_arn, &account.external_id)
            .await?;

        let mut accounts = Vec::new();
        let mut next_token: Option<String> = None;

        loop {
            let mut req = orgs.list_accounts();
            if let Some(ref token) = next_token {
                req = req.next_token(token);
            }

            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    let classified =
                        classify_aws_error("organizations:ListAccounts", &format!("{e:?}"));
                    if matches!(classified, DomainError::AwsAuthFailed(_)) {
                        // Standalone account without Organizations access: return self as sole linked account.
                        return Ok(vec![LinkedAccount {
                            tenant_id: account.tenant_id,
                            cloud_account_id: account.id,
                            sub_account_id: account.external_account_id.clone(),
                            account_name: account.display_name.clone(),
                            account_email: None,
                            status: "ACTIVE".to_owned(),
                            discovered_at: Utc::now(),
                        }]);
                    }
                    return Err(classified);
                }
            };

            for item in resp.accounts() {
                let Some(id) = item.id() else {
                    continue;
                };
                accounts.push(LinkedAccount {
                    tenant_id: account.tenant_id,
                    cloud_account_id: account.id,
                    sub_account_id: id.to_owned(),
                    account_name: item.name().unwrap_or(id).to_owned(),
                    account_email: item.email().map(ToOwned::to_owned),
                    status: item
                        .status()
                        .map(|s| s.as_str().to_owned())
                        .unwrap_or_else(|| "ACTIVE".to_owned()),
                    discovered_at: Utc::now(),
                });
            }

            next_token = resp.next_token().map(ToOwned::to_owned);
            if next_token.is_none() {
                break;
            }
        }

        Ok(accounts)
    }
}

impl AccountVerifier for AwsAccountVerifier {
    fn verify_connection<'a>(
        &'a self,
        role_arn: &'a str,
        external_id: &'a str,
    ) -> BoxFuture<'a, Result<PermissionProbeResult, DomainError>> {
        Box::pin(async move { self.verify_connection_inner(role_arn, external_id).await })
    }

    fn discover_linked_accounts<'a>(
        &'a self,
        account: &'a CloudAccount,
    ) -> BoxFuture<'a, Result<Vec<LinkedAccount>, DomainError>> {
        Box::pin(async move { self.discover_linked_accounts_inner(account).await })
    }
}
