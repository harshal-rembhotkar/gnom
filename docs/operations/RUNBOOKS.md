# gnom Operational Runbooks

Actionable playbooks for diagnosing and resolving production alerts in Milestone 1.

---

## Runbook 1: AWS Authentication Failure (`sync_status = auth_error`)

**Symptoms:**
- Account appears with status `auth_error` on `/accounts` or `GET /api/v1/accounts/{id}`.
- Worker logs show `AwsAuthFailed` (`AccessDenied`, `InvalidClientTokenId`, or `NotAuthorized`); job moved directly to `dead_letter` without burning retries.

**Diagnosis & Resolution:**
1. Inspect `last_error` on the account (`GET /api/v1/accounts/{id}`).
2. Verify the customer IAM Role trust policy still trusts `arn:aws:iam::<GNOM_AWS_HOST_ACCOUNT_ID>:root` and includes the exact `sts:ExternalId` generated during onboarding.
3. Verify the attached inline/managed policy still permits Tier 0 actions (`ce:GetCostAndUsage`, `ce:GetDimensionValues`, `ce:GetTags`, `ce:GetAnomalies`, `organizations:DescribeOrganization`, `organizations:ListAccounts`).
4. Verify Cost Explorer is enabled in the customer AWS payer/standalone account (AWS returns `AccessDenied` or opt-in error until enabled in AWS Billing Console).
5. Once IAM is fixed, click **Test Connection** (`POST /api/v1/accounts/{id}/test-connection`) to clear `auth_error`, then replay any dead-lettered sync job via `/operations` (`POST /api/v1/jobs/{id}/replay`).

---

## Runbook 2: AWS Cost Explorer Throttling or Daily Quota Exceeded

**Symptoms:**
- Spike in Prometheus counter `gnom_aws_throttled_requests_total{service="costexplorer"}` or logs showing `QuotaExceeded: daily quota exceeded for ce:GetCostAndUsage`.

**Diagnosis & Resolution:**
1. **Throttling (`AwsThrottled`):** Retryable automatically with jittered exponential backoff (`5s`..`900s`). Already-committed `(window, slice)` checkpoints are preserved in `ingestion_checkpoints` so retries never re-fetch completed slices.
2. **Daily Quota Exceeded (`GNOM_DAILY_CE_QUOTA_PER_ACCOUNT`, default `200`):**
   - Check per-account call volume in `account_daily_api_usage` (scoped to tenant).
   - Confirm no runaway external automation is calling `POST /api/v1/accounts/{id}/sync` in a loop (normal dedupe prevents duplicate concurrent jobs, but repeated sequential triggers can consume quota).
   - For very large AWS Organizations during initial 12-month backfill (which needs `12 months × 4 slices = 48+` pages), temporarily raise `GNOM_DAILY_CE_QUOTA_PER_ACCOUNT` (e.g. `400`) on `gnom-worker`, replay the job, and restore the cap afterwards.

---

## Runbook 3: Reconciliation Mismatch (`gnom_reconciliation_mismatch_total > 0`)

**Symptoms:**
- `ingestion_runs.reconciliation_status = 'mismatch'`, account `sync_status = 'degraded'`, dashboard shows **Mismatch** badge.

**Diagnosis & Resolution:**
1. Inspect `reconciliation_details` via `GET /api/v1/accounts/{id}/ingestion-runs`.
2. Check which grouped slice (`account_service`, `service_region`, `charge_category`) diverged from `org_total` beyond `$0.0001` (or if mixed currencies were returned).
3. Common causes:
   - AWS mid-day billing restatement occurred between fetching slice 1 (`org_total`) and slice 3 (`service_region`).
   - Trigger a fresh incremental sync (`POST /api/v1/accounts/{id}/sync`) to re-fetch all four slices consistently and re-verify reconciliation.
4. If mismatch persists across two consecutive runs on a closed month, capture the `reconciliation_details` JSON and compare against AWS Cost Explorer console totals for that exact `[window_start, window_end)` and `UnblendedCost` / `AmortizedCost`.

---

## Runbook 4: Dead-Letter Queue (DLQ) Growth (`gnom_jobs_dead_letter_total`)

**Symptoms:**
- Prometheus alert on `increase(gnom_jobs_dead_letter_total[15m]) > 0`.

**Diagnosis & Resolution:**
1. Open `/operations` (requires `finops_admin` or `org_admin`) or call `GET /api/v1/jobs/dead-letter`.
2. Review `last_error`, `job_type`, `attempts`, and `payload`.
3. Resolve the root cause (e.g., IAM permissions, temporary AWS outage, DB partition gap).
4. Replay the job via `POST /api/v1/jobs/{id}/replay`. The replay is recorded in append-only `audit_logs` (`job.dead_letter_replayed`) and immediately wakes workers via `NOTIFY gnom_jobs_wakeup`.

---

## Runbook 5: Readiness Probe Failing (`GET /readyz` returns `503`)

**Symptoms:**
- Load balancer marks `gnom-api` unhealthy; `/readyz` returns HTTP `503` (`application/problem+json`).

**Diagnosis & Resolution:**
1. Check `gnom-api` structured JSON logs for `readiness probe database check failed`.
2. Verify PostgreSQL 17 availability, TLS certificate validity, and `gnom_app` credential rotation state.
3. Check active connection counts (`pg_stat_activity`) against `max_connections` and pool sizing (`PoolConfig` default `max_connections = 20` per replica).

---

## Runbook 6: OIDC / JWKS Verification Failures (`401 Unauthorized`)

**Symptoms:**
- Authenticated users receive `401 Unauthorized` (`OIDC discovery unavailable` or `signing key not found in JWKS`).

**Diagnosis & Resolution:**
1. Verify network egress from `gnom-api` to `GNOM_OIDC_ISSUER_URL/.well-known/openid-configuration` (or `GNOM_OIDC_JWKS_URI`).
2. Verify the IdP access token includes `aud` matching `GNOM_OIDC_AUDIENCE` (for local Keycloak, verify the `gnom-api-audience` mapper in `deploy/keycloak/gnom-realm.json`) and signs with `RS256/384/512` or `ES256/384`.
3. `OidcVerifier` automatically refreshes JWKS on unknown `kid` (rate-limited to once every 15s, normal TTL 300s), so key rotations heal automatically once the IdP publishes the new JWK.
