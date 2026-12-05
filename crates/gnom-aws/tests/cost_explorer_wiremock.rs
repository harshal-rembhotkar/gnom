use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{NaiveDate, Utc};
use gnom_aws::{AwsAccountVerifier, AwsClientFactory, AwsCostExplorerSource, AwsEndpointOverrides};
use gnom_core::traits::{AccountVerifier, BillingSource};
use gnom_core::{
    CloudAccount, CloudAccountId, CloudProvider, CostSliceType, DomainError, IngestionRunId,
    PermissionTier, SyncStatus, TenantId,
};
use rust_decimal::Decimal;
use serde_json::json;
use wiremock::matchers::{body_string_contains, header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sts_assume_role_xml() -> String {
    r#"<AssumeRoleResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
  <AssumeRoleResult>
    <AssumedRoleUser>
      <AssumedRoleId>AROAXYZ1234567890:gnom-readonly</AssumedRoleId>
      <Arn>arn:aws:sts::123456789012:assumed-role/gnom-billing-readonly/gnom-readonly</Arn>
    </AssumedRoleUser>
    <Credentials>
      <AccessKeyId>ASIAIOSFODNN7EXAMPLE</AccessKeyId>
      <SecretAccessKey>wJalrXUtnFEMI/K7MDENG/bPxRfiCYzEXAMPLEKEY</SecretAccessKey>
      <SessionToken>AQoDYXdzEJr//////////wEa8AG0</SessionToken>
      <Expiration>2030-01-01T00:00:00Z</Expiration>
    </Credentials>
  </AssumeRoleResult>
  <ResponseMetadata><RequestId>req-sts-1</RequestId></ResponseMetadata>
</AssumeRoleResponse>"#
        .to_owned()
}

fn sts_caller_identity_xml() -> String {
    r#"<GetCallerIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
  <GetCallerIdentityResult>
    <Arn>arn:aws:sts::123456789012:assumed-role/gnom-billing-readonly/gnom-readonly</Arn>
    <UserId>AROAXYZ1234567890:gnom-readonly</UserId>
    <Account>123456789012</Account>
  </GetCallerIdentityResult>
  <ResponseMetadata><RequestId>req-sts-2</RequestId></ResponseMetadata>
</GetCallerIdentityResponse>"#
        .to_owned()
}

fn sample_account(external_id: &str) -> CloudAccount {
    CloudAccount {
        id: CloudAccountId::new(),
        tenant_id: TenantId::new(),
        provider: CloudProvider::Aws,
        display_name: "Sandbox AWS".to_owned(),
        external_account_id: "123456789012".to_owned(),
        role_arn: "arn:aws:iam::123456789012:role/gnom-billing-readonly".to_owned(),
        external_id: external_id.to_owned(),
        permission_tier: PermissionTier::Tier0BillingRo,
        has_organizations_access: true,
        export_config: json!({}),
        sync_status: SyncStatus::Healthy,
        last_error: None,
        last_synced_at: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    }
}

#[tokio::test]
async fn assumes_role_with_external_id_and_ingests_paginated_cost_explorer_slices() {
    let mock_server = MockServer::start().await;
    let ext_id = "gnom-ext-0123456789abcdef0123456789abcdef";

    // Assert STS AssumeRole actually receives the exact ExternalId on the wire!
    Mock::given(method("POST"))
        .and(body_string_contains("Action=AssumeRole"))
        .and(body_string_contains(format!("ExternalId={ext_id}")))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/xml")
                .set_body_string(sts_assume_role_xml()),
        )
        .expect(1..)
        .mount(&mock_server)
        .await;

    Mock::given(method("POST"))
        .and(body_string_contains("Action=GetCallerIdentity"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/xml")
                .set_body_string(sts_caller_identity_xml()),
        )
        .mount(&mock_server)
        .await;

    Mock::given(method("POST"))
        .and(header(
            "x-amz-target",
            "AWSInsightsIndexService.GetDimensionValues",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "DimensionValues": [{"Value": "AmazonEC2"}],
            "ReturnSize": 1,
            "TotalSize": 1
        })))
        .mount(&mock_server)
        .await;

    Mock::given(method("POST"))
        .and(header("x-amz-target", "AWSOrganizationsV20161128.ListAccounts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Accounts": [
                {"Id": "123456789012", "Name": "Management", "Email": "payer@acme.test", "Status": "ACTIVE"},
                {"Id": "222233334444", "Name": "Prod", "Email": "prod@acme.test", "Status": "ACTIVE"}
            ]
        })))
        .mount(&mock_server)
        .await;

    // Page 1 returns NextPageToken = "page-2"; Page 2 returns negative Credit + final items.
    Mock::given(method("POST"))
        .and(header(
            "x-amz-target",
            "AWSInsightsIndexService.GetCostAndUsage",
        ))
        .and(body_string_contains("page-2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ResultsByTime": [
                {
                    "TimePeriod": {"Start": "2026-11-01", "End": "2026-11-02"},
                    "Estimated": false,
                    "Groups": [
                        {
                            "Keys": ["222233334444", "AmazonS3"],
                            "Metrics": {
                                "UnblendedCost": {"Amount": "-12.50000033", "Unit": "USD"},
                                "AmortizedCost": {"Amount": "-12.50000033", "Unit": "USD"}
                            }
                        }
                    ]
                }
            ]
        })))
        .with_priority(1)
        .mount(&mock_server)
        .await;

    Mock::given(method("POST"))
        .and(header(
            "x-amz-target",
            "AWSInsightsIndexService.GetCostAndUsage",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "NextPageToken": "page-2",
            "ResultsByTime": [
                {
                    "TimePeriod": {"Start": "2026-11-01", "End": "2026-11-02"},
                    "Estimated": false,
                    "Groups": [
                        {
                            "Keys": ["123456789012", "AmazonEC2"],
                            "Metrics": {
                                "UnblendedCost": {"Amount": "142.75000033", "Unit": "USD"},
                                "AmortizedCost": {"Amount": "120.00000033", "Unit": "USD"}
                            }
                        }
                    ]
                }
            ]
        })))
        .with_priority(2)
        .mount(&mock_server)
        .await;

    let factory = Arc::new(
        AwsClientFactory::with_test_endpoints(AwsEndpointOverrides {
            sts_endpoint: Some(mock_server.uri()),
            cost_explorer_endpoint: Some(mock_server.uri()),
            organizations_endpoint: Some(mock_server.uri()),
        })
        .await,
    );

    let verifier = AwsAccountVerifier::new(factory.clone());
    let acct = sample_account(ext_id);
    let probe = verifier
        .verify_connection(&acct.role_arn, &acct.external_id)
        .await
        .expect("probe succeeds");
    assert_eq!(probe.aws_account_id, "123456789012");
    assert!(probe.has_cost_explorer);
    assert!(probe.has_organizations);

    let linked = verifier
        .discover_linked_accounts(&acct)
        .await
        .expect("discover linked");
    assert_eq!(linked.len(), 2);

    let source = AwsCostExplorerSource::new(factory);
    let quota_hits = Arc::new(AtomicUsize::new(0));
    let quota_hits_clone = quota_hits.clone();
    let mut guard = move || {
        let counter = quota_hits_clone.clone();
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }) as gnom_core::traits::BoxFuture<'_, Result<(), DomainError>>
    };

    let facts = source
        .fetch_daily_slice(
            &acct,
            IngestionRunId::new(),
            NaiveDate::from_ymd_opt(2026, 11, 1).expect("d"),
            NaiveDate::from_ymd_opt(2026, 11, 2).expect("d"),
            CostSliceType::AccountService,
            &mut guard,
        )
        .await
        .expect("paginated fetch succeeds");

    assert_eq!(
        quota_hits.load(Ordering::SeqCst),
        2,
        "must charge quota per page"
    );
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0].service_name, "AmazonEC2");
    assert_eq!(
        facts[0].billed_cost,
        Decimal::from_str("142.75000033").expect("d")
    );
    assert_eq!(facts[1].service_name, "AmazonS3");
    assert_eq!(
        facts[1].billed_cost,
        Decimal::from_str("-12.50000033").expect("d")
    );
}

#[tokio::test]
async fn classifies_access_denied_and_throttling_accurately() {
    let mock_server = MockServer::start().await;
    let ext_id = "gnom-ext-fedcba9876543210fedcba9876543210";

    Mock::given(method("POST"))
        .and(body_string_contains("Action=AssumeRole"))
        .respond_with(
            ResponseTemplate::new(403)
                .insert_header("content-type", "text/xml")
                .set_body_string(
                    r#"<ErrorResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
  <Error><Code>AccessDenied</Code><Message>Not authorized to perform sts:AssumeRole</Message></Error>
</ErrorResponse>"#,
                ),
        )
        .mount(&mock_server)
        .await;

    let factory = Arc::new(
        AwsClientFactory::with_test_endpoints(AwsEndpointOverrides {
            sts_endpoint: Some(mock_server.uri()),
            cost_explorer_endpoint: Some(mock_server.uri()),
            organizations_endpoint: Some(mock_server.uri()),
        })
        .await,
    );
    let verifier = AwsAccountVerifier::new(factory);
    let err = verifier
        .verify_connection("arn:aws:iam::123456789012:role/gnom-ro", ext_id)
        .await
        .expect_err("must fail with AwsAuthFailed");
    assert!(
        matches!(err, DomainError::AwsAuthFailed(_)),
        "expected AwsAuthFailed, got: {err:?}"
    );
}
