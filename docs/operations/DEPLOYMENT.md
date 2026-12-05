# gnom Deployment Guide

This guide covers local development with Docker Compose (PostgreSQL 17 + Keycloak 26) and production container deployment.

---

## 1. Architecture & Runtime Binaries

The backend ships as a single static-linked Rust binary (`gnom`, built from `crates/gnom-cli` via `Dockerfile.backend`) with five subcommands:

| Subcommand | Purpose | Required DB Role |
|---|---|---|
| `gnom migrate` | Applies SQLx migrations (`0001_roles_and_identity.sql`, `0002_billing_and_jobs.sql`) | Privileged migrator (`MIGRATION_DATABASE_URL`) |
| `gnom api` | Serves versioned REST API (`/api/v1/*`), `/healthz`, `/readyz` on `GNOM_API_BIND` (`0.0.0.0:8080`) and Prometheus `/metrics` on `GNOM_METRICS_BIND` (`127.0.0.1:9090`) | Non-superuser `gnom_app` (`NOBYPASSRLS`) |
| `gnom worker` | Runs durable `FOR UPDATE SKIP LOCKED` + `LISTEN gnom_jobs_wakeup` ingestion & reconciliation worker + hourly scheduler | Non-superuser `gnom_app` (`NOBYPASSRLS`) |
| `gnom all` | Runs `api` and `worker` together in a single process (convenience mode for local development) | Non-superuser `gnom_app` (`NOBYPASSRLS`) |
| `gnom openapi` | Deterministically emits the OpenAPI 3.1 JSON spec to stdout without database access | None |

---

## 2. Local Development Stack (Docker Compose + Keycloak)

1. Copy `.env.example` to `.env` if you need to customize `GNOM_AWS_HOST_ACCOUNT_ID` or `GNOM_AWS_REGION`.
2. Start the full stack:
   ```bash
   docker compose up --build
   ```
3. Services started by `docker-compose.yml`:
   - **PostgreSQL 17:** `localhost:5432` (`gnom` database; `gnom-migrate` creates non-superuser `gnom_app` with `FORCE ROW LEVEL SECURITY` on all tenant tables).
   - **Keycloak 26.1:** `http://localhost:8081` (auto-imports `deploy/keycloak/gnom-realm.json` with realm `gnom`, PKCE client `gnom-web`, audience mapper `gnom-api`, and seeded dev users):
     - `admin@gnom.local` / `gnom-dev-admin-password`
     - `engineer@gnom.local` / `gnom-dev-engineer-password`
     - `viewer@gnom.local` / `gnom-dev-viewer-password`
   - **gnom API:** `http://localhost:8080` (health: `/healthz`, readiness: `/readyz`; Prometheus metrics on `http://127.0.0.1:9090/metrics`).
   - **gnom Worker:** background container polling & listening on `gnom_jobs_wakeup`.
   - **gnom Web Dashboard:** `http://localhost:3000`.

4. Sign in at `http://localhost:3000` using Keycloak PKCE, create your first organization (`POST /api/v1/tenants`), and follow the AWS Account Onboarding wizard at `/accounts`.

---

## 3. Production Deployment Requirements

Use `docker-compose.prod.yml` (or your Kubernetes/ECS manifests referencing the same images and environment contract).

### Mandatory Fail-Fast Startup Checks (`GNOM_ENV=production`)
When `GNOM_ENV=production`, `gnom` refuses to start if any of the following fail:
- `GNOM_OIDC_ISSUER_URL` (and optional `GNOM_OIDC_JWKS_URI`) must use `https://`.
- `DATABASE_URL` and `MIGRATION_DATABASE_URL` must **not** contain `sslmode=disable` or development placeholder credentials (`changeme`, `dev_password`, `gnom_app_dev_password`, `postgres:postgres@`).
- `GNOM_AWS_HOST_ACCOUNT_ID` must be a valid 12-digit AWS account ID and must **not** be `000000000000`.
- `GNOM_CORS_ALLOWED_ORIGINS` must list explicit origins and must **not** include `*`.

### Environment Variable Reference

| Variable | Required | Default | Description |
|---|---|---|---|
| `GNOM_ENV` | Yes | `development` | `development`, `staging`, or `production` |
| `DATABASE_URL` | Yes | — | Non-superuser `gnom_app` PostgreSQL 17 connection URI (`SecretString`, redacted in logs) |
| `MIGRATION_DATABASE_URL` | For `migrate` | falls back to `DATABASE_URL` | Privileged PostgreSQL connection URI used exclusively by `gnom migrate` |
| `GNOM_API_BIND` | No | `0.0.0.0:8080` | Public/ingress HTTP API bind address |
| `GNOM_METRICS_BIND` | No | `127.0.0.1:9090` | Private Prometheus `/metrics` listener (never expose publicly) |
| `GNOM_OIDC_ISSUER_URL` | Yes | `http://localhost:8081/realms/gnom` | Standards-compliant OIDC issuer URL (Keycloak, Auth0, Okta, Cognito, Entra ID, Clerk) |
| `GNOM_OIDC_AUDIENCE` | Yes | `gnom-api` | Expected JWT `aud` claim |
| `GNOM_OIDC_JWKS_URI` | No | discovered via `.well-known/openid-configuration` | Optional explicit JWKS URI override |
| `GNOM_CORS_ALLOWED_ORIGINS` | Yes | `http://localhost:3000` | Comma-separated origin allowlist |
| `GNOM_AWS_HOST_ACCOUNT_ID` | Yes | `000000000000` | 12-digit AWS account ID hosting gnom backend (used in customer Tier 0 trust policies) |
| `GNOM_AWS_REGION` | No | `us-east-1` | Default AWS SDK region (Cost Explorer API is always `us-east-1`) |
| `GNOM_OTEL_EXPORTER_OTLP_ENDPOINT` | No | unset | Optional OTLP HTTP traces endpoint (e.g., `http://otel-collector:4318/v1/traces`) |
| `GNOM_WORKER_CONCURRENCY` | No | `4` | Concurrent worker slots per worker replica |
| `GNOM_WORKER_LEASE_SECONDS` | No | `90` | Job lease duration (`>= 15`); heartbeat renews at `lease / 2` |
| `GNOM_MAX_CONCURRENT_SYNC_JOBS_PER_TENANT` | No | `5` | Active queued/running job cap per tenant |
| `GNOM_DAILY_CE_QUOTA_PER_ACCOUNT` | No | `200` | Hard daily `ce:GetCostAndUsage` API request cap per cloud account |
| `GNOM_RATE_LIMIT_PERIOD_MS` | No | `100` | Token replenishment period (ms) per client key |
| `GNOM_RATE_LIMIT_BURST` | No | `40` | Maximum burst size per client key |

### AWS Host Identity (Zero Static Keys)
- Attach an IAM role to the `gnom-api` and `gnom-worker` runtime (EKS IRSA / Pod Identity, ECS Task Role, or EC2 Instance Profile) with permission to call `sts:AssumeRole` on customer roles.
- **Never** inject long-term `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` into production containers.
- Rotate the `gnom_app` database password via your secret manager (AWS Secrets Manager / Vault / ExternalSecrets) after initial migration (`ALTER ROLE gnom_app WITH PASSWORD '...'`).

---

## 4. Observability & Scraping

- **Logs:** Structured JSON on stdout (`tracing-subscriber`), containing `request_id`, `span`, and structured error fields. Secrets (`SecretString`) and `external_id` are redacted.
- **Prometheus Metrics (`GET http://127.0.0.1:9090/metrics`):**
  - `gnom_http_requests_total{method,path,status}`
  - `gnom_http_request_duration_seconds{method,path}`
  - `gnom_jobs_enqueued_total{job_type}`
  - `gnom_jobs_succeeded_total{job_type}`
  - `gnom_jobs_reclaimed_total`
  - `gnom_jobs_dead_letter_total{job_type}`
  - `gnom_job_duration_seconds{job_type}`
  - `gnom_aws_ce_requests_total{slice_type}`
  - `gnom_aws_throttled_requests_total{service}`
  - `gnom_reconciliation_mismatch_total`
- **Distributed Tracing:** Set `GNOM_OTEL_EXPORTER_OTLP_ENDPOINT` to export W3C TraceContext spans over OTLP HTTP.
