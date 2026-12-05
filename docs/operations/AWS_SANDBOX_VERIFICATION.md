# gnom Live AWS Sandbox Verification Checklist

This checklist is **mandatory** before certifying Milestone 1 against a live AWS account (Safeguard #3). Automated CI verifies STS `AssumeRole` + `ExternalId`, pagination, credits, and error classification via wiremock HTTP fixtures; this runbook validates live AWS IAM, STS, Organizations, and Cost Explorer behavior end-to-end.

---

## Prerequisites

1. A live AWS Sandbox account (payer or standalone) with **AWS Cost Explorer enabled** (enable at least 24 hours prior in AWS Billing Console).
2. The `gnom` stack running (via `docker compose up --build` or staging deployment) with host IAM credentials able to call `sts:AssumeRole` and `GNOM_AWS_HOST_ACCOUNT_ID` set to your host AWS account's 12-digit ID.
3. Signed-in `org_admin` user in `gnom` (e.g., `admin@gnom.local` in local Keycloak).

---

## Verification Steps

### 1. Generate Onboarding Intent & Deploy Tier 0 Read-Only IAM Role
- [ ] In the web UI at `/accounts` (or `POST /api/v1/accounts/onboarding-intent`), generate an onboarding intent.
- [ ] Confirm the response returns a 256-bit `gnom-ext-...` ExternalId and least-privilege Tier 0 Terraform / CloudFormation templates (containing zero write/delete permissions and requiring `sts:ExternalId`).
- [ ] Deploy the role into your AWS Sandbox account using either:
  - Terraform: `deploy/aws-onboarding/tier0/terraform` with `gnom_host_account_id` and `external_id`, OR
  - CloudFormation: `deploy/aws-onboarding/tier0/cloudformation/gnom-tier0-readonly.yaml`.
- [ ] Copy the output `GnomRoleArn`.

### 2. Negative Security Verification (ExternalId Enforcement)
- [ ] Attempt to call `aws sts assume-role --role-arn <GnomRoleArn> --role-session-name test-no-ext` **without** `--external-id`.
- [ ] Confirm AWS rejects the call with `AccessDenied` (proving confused-deputy protection).

### 3. Connect Account & Verify Initial Backfill
- [ ] Submit the `display_name` and `role_arn` in `/accounts` (`POST /api/v1/accounts`).
- [ ] Confirm `201 Created` returns `probe.has_cost_explorer = true` and enqueues a `backfill_cost_explorer` job.
- [ ] Confirm `GET /api/v1/accounts` never exposes `external_id` in JSON responses.
- [ ] Monitor `gnom-worker` logs and `GET /api/v1/accounts/{id}/ingestion-runs` until the backfill run completes.
- [ ] Confirm `status = completed` and `reconciliation_status = verified` (with `max_abs_variance <= 0.0001`).

### 4. Financial Reconciliation Against AWS Cost Explorer Console
- [ ] Select a closed calendar month (e.g., last complete month) in both AWS Cost Explorer Console and the gnom dashboard (`/` and `/explorer`).
- [ ] Compare **Unblended** total spend: gnom `total_spend` matches AWS Cost Explorer Console (`UnblendedCost`) to the penny.
- [ ] Toggle to **Amortized**: gnom `total_spend` matches AWS Cost Explorer Console (`AmortizedCost`) to the penny.
- [ ] Export CSV from `/explorer` (`GET /api/v1/costs/export.csv`) and verify rows sum cleanly with Decimal precision.

### 5. Auth Error & Recovery Drill
- [ ] Temporarily remove `ce:GetCostAndUsage` (or alter `sts:ExternalId`) on the sandbox role and trigger **Test Connection** (`POST /api/v1/accounts/{id}/test-connection`).
- [ ] Confirm HTTP `502` RFC 7807 response and account transitions to `sync_status = auth_error`.
- [ ] Restore the IAM role policy, click **Test Connection** again, and confirm `sync_status` recovers cleanly.

---

## Operator Sign-Off

| Field | Value |
|---|---|
| Verified By | _(operator name)_ |
| Date (UTC) | _(YYYY-MM-DD)_ |
| AWS Sandbox Account ID (last 4) | _(xxxx)_ |
| Closed Month Compared | _(YYYY-MM)_ |
| Unblended Variance | _($0.0000)_ |
| Amortized Variance | _($0.0000)_ |
| Reconciliation Status | _(verified)_ |
