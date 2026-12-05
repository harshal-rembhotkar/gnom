# System Architecture — `gnom`

---

## 1. Architectural Style & Guiding Principles

`gnom` is designed as a **modular Rust monolith** with a single deployable Rust binary (`gnom`) supporting distinct operational modes (`api`, `worker`, `migrate`, `all`), backed by **PostgreSQL** and served through a **Next.js** frontend.

Key architectural principles (all architecture choices below are **Approved**):

1. **Modular Monolith over Premature Microservices (Approved):** Clean internal Cargo crate boundaries enforce domain isolation (e.g., financial math has zero dependency on AWS SDKs or LLMs) without distributed RPC latency, network serialization overhead, or multi-repo deployment drag. API pods and worker pods scale independently from the same container image.
2. **PostgreSQL-First State & Queuing for M1–M3 (Approved):** Transactional domain data, declarative monthly partitioned billing rollups (from Milestone 1), Row-Level Security (RLS), and durable background jobs (`FOR UPDATE SKIP LOCKED` + `LISTEN/NOTIFY`) live in PostgreSQL. Redis is intentionally deferred for M1–M3 until explicit horizontal scale triggers occur (see `docs/TECHNICAL_DECISIONS.md`, ADR-05).
3. **Production Foundations From Milestone 1 (Zero Planned Rewrites):** Declarative monthly range partitioning on `cost_daily_facts`, PostgreSQL `FORCE ROW LEVEL SECURITY`, production OIDC/JWKS authentication, OpenTelemetry tracing + Prometheus metrics, checkpointed ingestion, rate limiting, Docker deployment, and operational runbooks are built in Milestone 1 so subsequent milestones extend—rather than rewrite—the core.
4. **Strict Separation of Deterministic Truth vs. AI Advisory Layer (Pre-M4 Gate Approved):** All billing ingestion, normalization, decimal math, anomaly detection, and savings calculations run deterministically in `gnom-cost` and PostgreSQL. The `gnom-agents` crate (Milestone 4, with runtime selection deferred to the Pre-Milestone-4 Gate) is a strictly read-only consumer of `gnom-cost` query interfaces.
5. **Defense-in-Depth Security & Multi-Tenancy:** Cross-account STS `AssumeRole` with mandatory `ExternalId`, tiered least-privilege read-only IAM policies, PostgreSQL `FORCE ROW LEVEL SECURITY` paired with explicit `tenant_id` predicates, fail-fast secret management (`secrecy`), and strict isolation of untrusted AWS strings before LLM consumption.
6. **Multi-Cloud Canonical Schema Without Premature Connectors:** Internal billing tables follow the **FinOps FOCUS 1.2** model from Milestone 1 so AWS is first-class on Day 1 while GCP and Azure connectors can be added later without redesigning the cost engine, UI, or AI tools.

---

## 2. High-Level System Architecture

```mermaid
flowchart TD
    User["Engineering & FinOps Users"] --> NextUI["Next.js Frontend (App Router + TS Client)"]
    NextUI -->|"HTTPS REST / SSE (OIDC JWT)"| Api["gnom-api (Axum 0.8 + OpenAPI)"]

    subgraph CoreBackend["gnom Rust Binary (Single Image, Multi-Mode)"]
        Api --> CostEngine["gnom-cost (Deterministic Engine & Anomaly/Rule Logic)"]
        Api --> Agents["gnom-agents (M4: Read-Only AI Investigation Runtime)"]
        Worker["gnom-worker (Postgres SKIP LOCKED Job Runner)"] --> AwsConn["gnom-aws (STS AssumeRole, CE, S3 Parquet, COH, CW)"]
        Worker --> CostEngine
        Worker --> Agents
        Worker --> Actions["gnom-actions (M6: Opt-In Approval & Execution Plane)"]
    end

    Api --> Db[("PostgreSQL 16/17 (RLS + Monthly Partitions + Jobs)")]
    Worker --> Db
    CostEngine --> Db
    Agents -->|"Read-Only Deterministic Tools"| CostEngine

    AwsConn -->|"STS AssumeRole + ExternalId (Tier 0-2 RO)"| CustomerAws["Customer AWS Accounts (CE, Orgs, COH, CW, EC2/RDS)"]
    AwsConn -->|"Streaming Parquet Read (Tier 1 RO)"| CustomerS3["Customer S3 Bucket (FOCUS 1.2 / CUR 2.0 Exports)"]
    Actions -.->|"Separate Opt-In Role + ABAC (M6)"| CustomerAws

    Agents -->|"HTTPS (Timeouts + Budgets)"| LlmApi["LLM Provider API (Anthropic / OpenAI / OpenRouter)"]
    Worker -->|"Signed Webhooks"| Alerts["Slack / PagerDuty / Custom Webhooks"]

    Api --> Otel["OpenTelemetry Collector (Traces, Metrics, JSON Logs)"]
    Worker --> Otel
```

---

## 3. Rust Workspace & Crate Boundaries

Workspace crates are introduced **only when needed by their milestone** (no empty placeholder crates upfront).

### Core Workspace Crates (Milestones 1–3)

| Crate | Responsibility | Allowed Internal Dependencies | Explicitly Forbidden Dependencies |
| :--- | :--- | :--- | :--- |
| `gnom-core` | Pure forward-compatible domain models (`TenantId`, `Money`/`Decimal`, FOCUS-aligned `CostLineItem` / `CostDailyFact`, `CloudAccount`, `Anomaly`, `Recommendation`, RBAC roles), provider-agnostic traits (`BillingSource`, `InventorySource`, `RecommendationSource`), domain errors. Designed upfront so M2–M6 extend without rewriting M1 interfaces. | None (pure Rust + `rust_decimal`, `chrono`, `uuid`, `serde`, `thiserror`) | `sqlx`, `axum`, `aws-sdk-*`, LLM clients |
| `gnom-db` | SQLx PostgreSQL pool, migrations (including M1 monthly range partitioning on `cost_daily_facts` and `FORCE ROW LEVEL SECURITY`), `TenantTx` transaction wrapper (`SET LOCAL app.current_tenant_id`), RLS repositories, batch upserts, atomic window/period-swap helpers, `jobs` + `ingestion_runs` + `ingestion_checkpoints` + `idempotency_keys` tables. | `gnom-core` | `axum`, `aws-sdk-*`, LLM clients |
| `gnom-aws` | STS `AssumeRoleProvider` + ExternalId + bounded in-memory credential cache, IAM permission probe, Cost Explorer & Organizations clients (M1), FOCUS 1.2 / CUR 2.0 S3 Parquet streaming reader (M2), Cost Optimization Hub / Compute Optimizer / EC2 / RDS / CloudWatch / Tagging read-only collectors (M3). | `gnom-core` | `axum`, `sqlx` (returns domain types/streams, never mutates DB directly) |
| `gnom-cost` | Deterministic cost aggregation queries, cost-basis calculation (`Unblended`, `Effective/Amortized`, `NetAmortized`), single-currency enforcement, MoM/WoW/DoD deltas, forecasting, M1 intra-source & M2 cross-source reconciliation verifier, statistical anomaly detector (M3), optimization rule engine & savings deduplicator (M3). | `gnom-core`, `gnom-db` | `aws-sdk-*`, LLM clients, `axum` |
| `gnom-api` | Axum 0.8 router (`/api/v1/...`), `utoipa` + `utoipa-axum` OpenAPI 3.1 generation, production OIDC/JWKS JWT verifier (`jsonwebtoken`) + RBAC + `TenantContext` extractors, input validation (`validator`), per-replica rate limiting (`tower_governor`) + DB-backed operation quotas, `Idempotency-Key` middleware, request timeouts & body limits, cursor pagination, RFC 7807 Problem Details errors, `/healthz` + `/readyz` + internal Prometheus `/metrics`, SSE handlers (M4). | `gnom-core`, `gnom-db`, `gnom-cost` (+ `gnom-agents` in M4, `gnom-actions` in M6) | Direct `aws-sdk-*` billing calls (except account onboarding verification via trait) |
| `gnom-cli` (`gnom` bin) | Process entrypoint (`gnom api`, `gnom worker`, `gnom migrate`, `gnom all`), fail-fast typed config validation, `secrecy::SecretString` secret handling, structured JSON `tracing` + OpenTelemetry OTLP + Prometheus initialization, graceful `SIGTERM` draining, job worker orchestration. | All workspace crates | Business logic (wiring only) |

### Deferred Crates (Added in Their Respective Milestones)

| Crate | Milestone | Responsibility | Hard Boundary Rule |
| :--- | :--- | :--- | :--- |
| `gnom-agents` | Milestone 4 | `AgentRuntime` trait, tenant-scoped read-only tool wrappers over `gnom-cost`/`gnom-db`, structured `InvestigationReport` + citation verifier, AWS tag prompt-injection sanitizer, token/latency budgets, Postgres audit persistence. | **Zero write tools**, zero direct AWS SDK imports, zero `println!` stdout side effects. |
| `gnom-actions` | Milestone 6 | Approval workflow state machine, dry-run validator, cryptographic plan hashing, policy/ABAC guardrail evaluator, opt-in separate execution IAM role runner, IaC PR generator. | Completely isolated from read-only `gnom-aws` credential cache; requires explicit `ExecutionRoleArn`. |

---

## 4. Subsystem Deep-Dives

### 4.1 AWS Integration, AssumeRole & Account Management
- **Authentication Mechanism:** `gnom`'s backend runs under its own AWS IAM identity (EKS Pod Identity / IRSA / ECS Task Role) whose sole cross-account permission is `sts:AssumeRole`. Customer accounts create an IAM Role trusting `gnom`'s AWS account principal with a mandatory `sts:ExternalId` condition matching a 256-bit cryptographically random token generated by `gnom` per cloud account connection.
- **Credential Lifecycle:** `gnom-aws` constructs per-connection `aws_config::sts::AssumeRoleProvider` instances sharing a pooled HTTP client and base `SdkConfig`, cached in a bounded in-memory LRU/TTL cache keyed by `(tenant_id, cloud_account_id, role_arn, permission_tier)`. Temporary STS credentials (15–60 min TTL) are never written to PostgreSQL or disk.
- **Tiered Least-Privilege IAM Policies:**
  - **Tier 0 — Billing Read-Only (Milestone 1):** `ce:GetCostAndUsage`, `ce:GetDimensionValues`, `ce:GetTags`, `ce:GetAnomalies`, `organizations:ListAccounts`, `organizations:DescribeOrganization`.
  - **Tier 1 — Data Exports S3 Read-Only (Milestone 2):** Tier 0 + `s3:GetObject`, `s3:ListBucket` strictly scoped to `arn:aws:s3:::<customer-export-bucket>/<prefix>/*`, plus `bcm-data-exports:GetExport`, `bcm-data-exports:ListExports`.
  - **Tier 2 — Resource & Utilization Read-Only (Milestone 3):** Tier 1 + `cost-optimization-hub:ListRecommendations`, `compute-optimizer:Get*`, `ec2:Describe*`, `rds:Describe*`, `elasticloadbalancing:Describe*`, `cloudwatch:GetMetricData`, `tag:GetResources`, `pricing:GetProducts`.
  - **Tier 3 — Opt-In Execution Role (Milestone 6):** **Separate IAM Role ARN** with narrow non-destructive actions conditioned on `aws:ResourceTag/gnom:managed = true`. Never merged into the read-only role.
- **Connection Health & Failure Isolation:** Onboarding runs a deterministic permission probe (calling lightweight read APIs) and stores detected capabilities (`has_ce`, `has_orgs`, `has_focus_s3`, `has_coh`). If STS returns `AccessDenied`, the account transitions to `auth_error` with exponential backoff (stopping retry storms) and alerts tenant admins without affecting other accounts.

### 4.2 Billing Ingestion & Normalization Pipeline
`gnom` uses a **hybrid two-tier ingestion strategy** so teams get immediate Day-1 value while graduating to full resource-level accuracy:

1. **Tier A — Cost Explorer Daily Ingestion (Milestone 1):**
   - Runs strictly in `gnom-worker` (never on API requests) to control AWS's `$0.01/request` Cost Explorer API cost, with a PostgreSQL-enforced daily per-account CE request quota and `gnom_aws_ce_requests_total` metric.
   - **Handling AWS Cost Explorer's 2-Dimension `GroupBy` Limit:** Because `GetCostAndUsage` allows at most two `GroupBy` dimensions per call, M1 ingests explicit, non-overlapping `slice_type` views (`account_service`, `service_region`, `charge_category`, and `org_total`) into the monthly partitioned `cost_daily_facts` table (`source_type = 'aws_cost_explorer'`). Every `gnom-cost` query filters strictly on one `slice_type` so totals can **never** double-count across slices.
   - **Chunked Checkpointed Backfill & Crash Recovery:** Initial 12-month backfill is split into deterministic monthly `[window_start, window_end)` checkpoints persisted in `ingestion_checkpoints`. Each window exhausts all `NextPageToken` pages and commits in a **single PostgreSQL transaction** (`BEGIN → upsert daily facts for window + update checkpoint status → COMMIT`). If a worker crashes on month 7 of 12, stale-lease reclamation resumes cleanly from month 7—zero duplicated financial records and zero wasted CE API fees for months 1–6.
   - **Incremental Sync & Restatement Window:** Scheduled daily sync refreshes a **rolling 5-day window** (capturing AWS's 24–72h settlement) plus, during days 1–10 of each month, re-syncs the **entire prior month** to capture invoice finalization adjustments.
   - **Idempotency:** Deterministic composite upsert key `(tenant_id, cloud_account_id, source_type, slice_type, usage_date, sub_account_id, service_name, region_id, charge_category, currency_code)`.
   - **M1 Intra-Source Reconciliation:** After each committed window, `gnom-cost` asserts `SUM(account_service) == SUM(service_region) == org_total` (tolerance `< $0.0001`), catching truncation, pagination, or partial-write anomalies immediately.
2. **Tier B — AWS Data Exports FOCUS 1.2 / CUR 2.0 Parquet Ingestion (Milestone 2):**
   - Primary format: **`FOCUS_1_2_AWS`** (60 columns: 57 FinOps FOCUS 1.2 standard + `x_Discounts`, `x_Operation`, `x_ServiceCode`), delivered to customer S3 as compressed Parquet + `manifest.json`.
   - Secondary adapter: **`COST_AND_USAGE_REPORT` (CUR 2.0)** mapped into the exact same canonical FOCUS-aligned internal model for customers with existing CUR 2.0 exports (including `INCLUDE_RESOURCES` and `INCLUDE_SPLIT_COST_ALLOCATION_DATA`).
   - **Manifest-Driven Idempotent Restatement:** AWS updates active billing periods daily and can restate closed months for up to ~2 weeks after month-end. Workers inspect `manifest.json` (`ETag` + `executionId` / `assemblyId`); if unchanged, the sync is a zero-cost no-op. If changed, the worker streams all Parquet files listed in the manifest in bounded Arrow `RecordBatch` chunks (e.g., 65,536 rows/batch), aggregates into a staging table / temporary batch tagged with `ingestion_run_id`, and executes an **atomic PostgreSQL transaction** replacing that `(tenant_id, cloud_account_id, billing_period)` slice and rebuilding its daily rollups.

```mermaid
sequenceDiagram
    participant Sched as "Job Scheduler (Postgres)"
    participant Worker as "gnom-worker"
    participant S3 as "Customer S3 (FOCUS 1.2 / CUR 2.0)"
    participant DB as "PostgreSQL (RLS + Partitions)"
    participant Cost as "gnom-cost (Reconcile & Anomaly)"

    Sched->>Worker: "Claim job (FOR UPDATE SKIP LOCKED + dedupe_key)"
    Worker->>S3: "GET manifest.json (STS AssumeRole + ExternalId)"
    S3-->>Worker: "Manifest (ETag, execution_id, parquet_keys[])"
    Worker->>DB: "Check ingestion_runs for (account, billing_period, manifest_etag)"
    alt "Manifest unchanged"
        Worker->>DB: "Mark job succeeded (no-op)"
    else "New or restated billing period"
        Worker->>DB: "Create ingestion_run (status=running)"
        loop "For each Parquet file (streaming row-group batches)"
            Worker->>S3: "Stream Parquet range/object"
            Worker->>Worker: "Normalize FOCUS 1.2 -> Canonical Decimal rows + Rollups"
            Worker->>DB: "COPY / Batch INSERT into staging_cost_daily"
        end
        Worker->>DB: "BEGIN TX: DELETE period rows -> INSERT from staging -> UPDATE ingestion_run=completed -> COMMIT"
        Worker->>Cost: "Enqueue post-ingestion jobs: reconcile_period + detect_anomalies"
    end
```

### 4.3 Deterministic Cost Calculation Engine (`gnom-cost`)
- **Fixed-Point Math Only:** All monetary values use `rust_decimal::Decimal` in Rust and `NUMERIC(24,10)` in PostgreSQL. No `f32`/`f64` is permitted in any summation, allocation, or reconciliation function.
- **Currency Safety & Explainability (M1+):** Every fact row stores ISO 4217 `currency_code`. `gnom-cost` refuses to silently sum rows with mismatched currencies (grouping by currency or returning an explicit error). Every API response carries `cost_basis`, `currency_code`, `source_type`, `data_as_of`, and `reconciliation_status` so every displayed number is auditable.
- **Explicit Cost Basis Support:**
  - `billed_cost` (Unblended / cash basis — matches monthly invoice cash outflows, including upfront RI/SP purchases on the day charged; M1+).
  - `effective_cost` (Amortized basis — spreads upfront/recurring Reserved Instance and Savings Plan commitments across the actual usage hours that consumed them; default for engineering optimization; M1+).
  - `net_effective_cost` (Net Amortized — incorporates EDP/PPA enterprise discounts and credits; M2+).
  - `list_cost` & `contracted_cost` (for calculating Effective Savings Rate `ESR = 1 - effective_cost / list_cost`; M2+).
- **Pre-Aggregated Partitioned Rollups:** Dashboard endpoints query indexed, declarative monthly partitioned tables (`cost_daily_facts` from M1; `cost_resource_daily` & tag rollups from M2) rather than scanning raw hourly rows, keeping p95 API latency `< 300ms`.
- **Two-Stage Reconciliation Verifier:**
  - **M1 (Intra-Source):** Verifies `SUM(account_service) == SUM(service_region) == org_total` per synced window (`< $0.0001` tolerance).
  - **M2 (Cross-Source & Invoice):** Compares FOCUS 1.2 / CUR 2.0 `SUM(billed_cost)` by account against Cost Explorer `UnblendedCost` and `InvoiceId` totals; variances exceeding `0.01%` (or `$1.00`) emit a `reconciliation_warning` metric and surface a banner in Sync Health.

### 4.4 Cost Anomaly Detection
- **Layer 1 — AWS Cost Anomaly Detection Import:** Periodically calls `ce:GetAnomalies` (read-only) to ingest AWS-identified anomalies and root-cause dimensions (`Service`, `Region`, `LinkedAccount`, `UsageType`).
- **Layer 2 — `gnom` Deterministic Statistical Engine:** Runs post-ingestion over daily `effective_cost` and `billed_cost` series grouped by `(account, service)` and `(account, service, region, usage_type)`:
  - Builds a trailing 28–56 day baseline segmented by **day-of-week** (weekday vs. weekend patterns are strong in engineering workloads).
  - Computes expected spend and dispersion using **Median & Median Absolute Deviation (MAD)** (resistant to prior spikes corrupting the baseline) alongside an **EWMA** trend guard.
  - Emits an anomaly only when **all three gates pass**:
    1. `abs_dollar_delta >= tenant_min_dollar_threshold` (default `$50/day`)
    2. `pct_delta >= tenant_min_pct_threshold` (default `25%`)
    3. `modified_z_score >= sensitivity_threshold` (default `3.5`)
  - Deduplicates overlapping AWS CAD and `gnom` statistical findings on the same `(account, service, date_window)` into one unified anomaly record with multiple detector attributions.

### 4.5 Resource Intelligence & Utilization Collectors (Milestone 3)
- Collects read-only resource state on a scheduled cadence (every 6–24h, jittered per account to avoid AWS API throttling):
  - **AWS Cost Optimization Hub (`ListRecommendations`)** & **Compute Optimizer** for deduplicated AWS-native rightsizing and idle findings across Organizations.
  - **Metadata Collectors:** EC2 instances, EBS volumes & snapshots, Elastic IPs, ALB/NLB load balancers, NAT Gateways, RDS instances, S3 bucket metadata, and tags (`resourcegroupstagging:GetResources`).
  - **CloudWatch Metric Batching:** Uses `cloudwatch:GetMetricData` (batched up to 500 metric queries per request) to fetch 14-day daily/hourly p50/p95 CPU, network, IOPS, and connection metrics for active resources with material monthly spend (skipping `<$5/mo` resources to minimize CloudWatch API charges!).

### 4.6 Optimization Recommendations Engine (Milestone 3)
- Evaluates deterministic rules over joined `(cost_resource_daily + resource_snapshots + cloudwatch_metrics + coh_findings)`.
- **Evidence Schema:** Every recommendation persists an immutable `evidence JSONB` document containing exact observation window timestamps, p95 utilization stats, current vs. recommended SKU/config, pricing unit rates, and the exact formula used to compute `estimated_monthly_savings`.
- **Savings Deduplication:** Resources are grouped by `resource_arn`. If multiple actions apply (e.g., *Terminate Idle EC2* vs. *Rightsize EC2* vs. *Purchase Savings Plan*), `gnom` marks one primary recommendation for headline total savings and flags alternatives as `mutually_exclusive_group_id` so total organization savings are never inflated.

### 4.7 AI Cost Investigation Agents (Milestone 4)
- **Strict Grounding Architecture:** `gnom-agents` exposes an internal `AgentRuntime` trait so the backend is decoupled from any third-party agent crate (see `docs/TECHNICAL_DECISIONS.md`, ADR-02 for our verified audit of `swarms-rs`).
- **Tenant-Scoped Read-Only Tool Surface:** Every investigation instantiates fresh per-request tool structs capturing `(Arc<DbPool>, TenantContext)`—never shared global state:
  - `get_cost_breakdown(time_range, group_by, filters, cost_basis)`
  - `get_cost_delta_drivers(baseline_range, comparison_range, top_n)`
  - `get_anomaly_details(anomaly_id)`
  - `get_resource_cost_history(resource_id, days)`
  - `get_resource_utilization(resource_id, days)`
  - `list_recommendations(filters, limit)`
  - `get_tag_coverage(time_range, tag_key)`
- **Prompt-Injection Defense:** Untrusted AWS metadata (resource names, EC2/S3 tag keys & values, CloudFormation stack names) is stripped of control sequences, length-capped, and wrapped in explicit data delimiters (`<untrusted_aws_metadata>...</untrusted_aws_metadata>`) before entering LLM context. Tools enforce read-only SQL queries and parameter validation via Rust types.
- **Structured Output & Citation Verification:** The runtime requests a strict JSON schema (`InvestigationReport`) and runs a **deterministic post-check** verifying that every referenced `tool_call_id` exists in the investigation's audit log and that cited dollar totals match the deterministic tool responses. Unverified numbers are flagged or rejected.
- **Guardrails & Auditability:** Hard limits on `max_turns` (default `6`), `max_tool_calls` (default `12`), wall-clock timeout (`60s`), and per-tenant monthly LLM token budget. Every step (prompt hash, tool calls, latency, input/output tokens, model ID) is persisted to `investigation_steps` in PostgreSQL.

### 4.8 Human Approval & Controlled Execution Plane (Future — Milestone 6)
- Completely separated from read-only operations in its own crate (`gnom-actions`) and IAM trust model.
- Supports two execution adapters: **IaC / GitOps PR Generator** (creates a Terraform/Pulumi PR with zero AWS write access) and **Direct AWS Action Runner** (uses the customer's separate opt-in Tier 3 IAM Role).

```mermaid
stateDiagram-v2
    [*] --> Proposed: "From Recommendation or Engineer"
    Proposed --> DryRunValidated: "DryRun API / IaC Plan passes"
    Proposed --> Failed: "DryRun / Policy check fails"
    DryRunValidated --> PendingApproval: "Plan hash computed + TTL set"
    PendingApproval --> Approved: "RBAC finops_admin approves (2-person if high risk)"
    PendingApproval --> Rejected: "Reviewer rejects"
    PendingApproval --> Expired: "Approval TTL elapsed"
    Approved --> Executing: "Worker assumes Tier 3 Execution Role"
    Executing --> Succeeded: "AWS API / PR merged + Audit logged"
    Executing --> Failed: "Execution error"
    Succeeded --> RolledBack: "Manual rollback triggered (if reversible)"
    Succeeded --> SavingsVerified: "Post-change billing confirms drop"
```

### 4.9 APIs, Authentication, Config/Secrets & Next.js Frontend Architecture
- **API Contract (M1+):** Versioned REST JSON API under `/api/v1/*` built on `axum 0.8` + `tower-http 0.7`, documented with `utoipa 6.0` + `utoipa-axum 0.3` emitting an authoritative `openapi.json` schema verified in CI.
- **Production API Hardening (M1+):**
  - Cursor-based pagination on all list endpoints with bounded `limit`.
  - Strict request validation (`validator 0.21`) returning RFC 7807 `application/problem+json` with structured field-level errors.
  - Per-replica token-bucket rate limiting (`tower_governor 0.8`) paired with atomic PostgreSQL quotas on expensive AWS operations (e.g., daily CE request cap, concurrent sync job cap).
  - `Idempotency-Key` middleware backed by PostgreSQL (`idempotency_keys`) on mutating endpoints (`POST /api/v1/accounts`, `POST /api/v1/accounts/{id}/sync`).
  - Request timeouts, max payload body limits, strict CORS allowlists, `X-Request-Id` propagation, `/healthz` (liveness) & `/readyz` (DB connectivity readiness), and SSE (`/api/v1/investigations/{id}/stream`, M4).
- **Authentication & RBAC (M1+):** Production OIDC/JWT validation (`jsonwebtoken 12.0` supporting RS256/ES256 + cached JWKS rotation + strict `iss`/`aud`/`exp`/`nbf` checks) mapped to internal PostgreSQL `users`, `tenants`, and `tenant_memberships` tables enforcing RBAC (`viewer`, `engineer`, `finops_admin`, `org_admin`). **Zero `DISABLE_AUTH` bypass flags in release builds**—local development runs a containerized OIDC provider (Keycloak or Dex in `docker-compose.yml`).
- **Configuration & Secret Management (M1+):** Typed 12-factor configuration validated fail-fast at startup (`GNOM_ENV=production` rejects placeholder secrets, non-TLS database URLs, or missing OIDC issuer). All secrets are wrapped in `secrecy::SecretString` so they are never serialized or printed in logs/debug output, and documented for injection via AWS Secrets Manager / ECS / Kubernetes External Secrets.
- **Frontend:** Next.js (App Router, TypeScript strict mode, Tailwind CSS + shadcn/ui, TanStack Query) consuming an auto-generated typed client (`openapi-typescript` + `openapi-fetch`). Next.js performs **zero** financial math and holds **zero** database or AWS credentials.

---

## 5. Core Data Model & Multi-Tenancy

### Entity-Relationship Overview

```mermaid
erDiagram
    tenants ||--o{ tenant_memberships : "has"
    users ||--o{ tenant_memberships : "belongs_to"
    tenants ||--o{ cloud_accounts : "connects"
    cloud_accounts ||--o{ ingestion_runs : "tracks"
    ingestion_runs ||--o{ ingestion_checkpoints : "checkpoints"
    cloud_accounts ||--o{ cost_daily_facts : "generates"
    cloud_accounts ||--o{ cost_resource_daily : "generates"
    cloud_accounts ||--o{ resources : "contains"
    cloud_accounts ||--o{ anomalies : "triggers"
    resources ||--o{ recommendations : "produces"
    tenants ||--o{ investigations : "runs"
    anomalies ||--o{ investigations : "analyzed_by"
    investigations ||--o{ investigation_steps : "records"
    tenants ||--o{ jobs : "queues"
    tenants ||--o{ idempotency_keys : "guards"
    tenants ||--o{ audit_logs : "records"

    tenants {
        uuid id PK
        text slug UK
        text name
        jsonb settings
        timestamptz created_at
    }
    users {
        uuid id PK
        text oidc_subject UK
        text email
        text display_name
        timestamptz created_at
    }
    tenant_memberships {
        uuid tenant_id PK
        uuid user_id PK
        text role
        timestamptz created_at
    }
    cloud_accounts {
        uuid id PK
        uuid tenant_id FK
        text provider
        text external_account_id
        text role_arn
        text external_id
        text permission_tier
        jsonb export_config
        text sync_status
        timestamptz last_synced_at
    }
    ingestion_runs {
        uuid id PK
        uuid tenant_id FK
        uuid cloud_account_id FK
        text source_type
        date billing_period_start
        text manifest_etag
        text status
        text reconciliation_status
        bigint rows_processed
        timestamptz completed_at
    }
    ingestion_checkpoints {
        uuid id PK
        uuid tenant_id FK
        uuid ingestion_run_id FK
        date window_start
        date window_end
        text slice_type
        text status
        timestamptz committed_at
    }
    cost_daily_facts {
        uuid tenant_id PK
        uuid cloud_account_id PK
        text source_type PK
        text slice_type PK
        date usage_date PK
        text sub_account_id
        text service_category
        text service_name
        text region_id
        text charge_category
        text currency_code
        numeric billed_cost
        numeric effective_cost
        numeric list_cost
        numeric usage_quantity
        jsonb provider_metadata
    }
    cost_resource_daily {
        uuid tenant_id PK
        uuid cloud_account_id PK
        date usage_date PK
        text resource_id
        text resource_type
        text service_name
        text region_id
        numeric billed_cost
        numeric effective_cost
        jsonb tags
    }
    anomalies {
        uuid id PK
        uuid tenant_id FK
        uuid cloud_account_id FK
        date anomaly_date
        text detector_source
        text service_name
        text region_id
        numeric expected_cost
        numeric actual_cost
        numeric dollar_impact
        text status
    }
    recommendations {
        uuid id PK
        uuid tenant_id FK
        uuid cloud_account_id FK
        text resource_id
        text rule_id
        text mutually_exclusive_group_id
        numeric est_monthly_savings
        text cost_basis
        text risk_level
        numeric confidence_score
        jsonb evidence
        text status
    }
    investigations {
        uuid id PK
        uuid tenant_id FK
        uuid anomaly_id FK
        uuid created_by FK
        text prompt
        text status
        jsonb structured_report
        integer total_input_tokens
        integer total_output_tokens
        timestamptz created_at
    }
    jobs {
        uuid id PK
        uuid tenant_id FK
        text job_type
        text dedupe_key UK
        jsonb payload
        text traceparent
        text status
        integer attempts
        timestamptz run_after
        timestamptz lease_expires_at
    }
    idempotency_keys {
        uuid tenant_id PK
        text key PK
        text request_hash
        integer response_status
        jsonb response_body
        timestamptz expires_at
    }
```

### Multi-Tenant Isolation & Partitioning Mechanics (Mandatory from Milestone 1)
- **PostgreSQL Row-Level Security (RLS):**
  - Every tenant-owned table includes `tenant_id UUID NOT NULL` and enables `ALTER TABLE ... ENABLE ROW LEVEL SECURITY; ALTER TABLE ... FORCE ROW LEVEL SECURITY;` with policy `USING (tenant_id = current_setting('app.current_tenant_id', true)::uuid)`.
  - The runtime application connects as a non-superuser role (`gnom_app` without `BYPASSRLS`), while migrations run under a separate privileged `gnom_migrator` role.
  - `gnom-db` provides a `TenantTx` helper that acquires a connection, begins a transaction, and executes `SELECT set_config('app.current_tenant_id', $1, true)` (`is_local = true`, scoped strictly to the transaction—never leaking across pooled connections).
  - Defense in depth: SQLx queries *also* include explicit `WHERE tenant_id = $1` filters so indexes `(tenant_id, usage_date, ...)` are always hit and bugs fail closed.
- **Declarative Monthly Partitioning From Day 1:** `cost_daily_facts` is created with native PostgreSQL declarative `PARTITION BY RANGE (usage_date)` **in Milestone 1** (paired with an automated partition-ensuring job pre-creating monthly partitions 3 months ahead), eliminating any future table-rewrite migration when Milestone 2 adds FOCUS 1.2 / CUR 2.0 volume and partitioned `cost_resource_daily`.

---

## 6. Multi-Cloud Extensibility Strategy

To avoid premature multi-cloud complexity while preventing an AWS-locked rewrite:
- **Canonical FOCUS 1.2 Alignment:** Billing columns (`provider`, `billing_account_id`, `sub_account_id`, `service_category`, `service_name`, `region_id`, `resource_id`, `charge_category`, `billed_cost`, `effective_cost`, `list_cost`, `contracted_cost`, `tags`) follow FinOps FOCUS 1.2 semantics. AWS-specific fields (`x_Operation`, `x_Discounts`, `x_ServiceCode`, Cost Explorer usage types) live in `provider_metadata JSONB`.
- **Provider Traits in `gnom-core`:**
  - `BillingSource`: discovers available periods/manifests and yields normalized `CostLineItem` batches.
  - `InventorySource`: yields normalized `ResourceSnapshot` and utilization summaries.
  - `RecommendationSource`: imports native provider recommendations (AWS COH, later GCP Recommender / Azure Advisor).
- Adding GCP (BigQuery FOCUS export) or Azure (Cost Management FOCUS export) requires implementing a new `gnom-gcp` or `gnom-azure` crate; `gnom-cost`, `gnom-db`, `gnom-api`, `gnom-agents`, and Next.js require minimal or zero changes.

---

## 7. Observability, Reliability & Deployment Topology

### Observability (Delivered in Milestone 1; Extended With Alert Packs in Milestone 5)
- **Structured Logging:** `tracing` + `tracing-subscriber` outputting JSON logs to stdout with mandatory correlation fields (`request_id`, `trace_id`, `tenant_id`, `cloud_account_id`, `ingestion_run_id`, `job_id`) and zero secret values (`secrecy`).
- **Distributed Tracing:** `opentelemetry 0.33.1` + `opentelemetry_sdk 0.33.1` + `opentelemetry-otlp 0.33.1` + `tracing-opentelemetry 0.34.0` exporting OTLP spans from HTTP handlers → persisted `traceparent` on Postgres `jobs` → background worker → AWS SDK / LLM HTTP calls.
- **Metrics (Prometheus `/metrics` via `metrics 0.25.1` + `metrics-exporter-prometheus 0.19.0` on internal admin port):**
  - `gnom_aws_ce_requests_total{tenant_id}` (hard visibility into `$0.01/req` Cost Explorer spend)
  - `gnom_ingestion_lag_seconds`, `gnom_ingestion_rows_total`, `gnom_reconciliation_variance_pct`
  - `gnom_jobs_queued`, `gnom_jobs_reclaimed_total`, `gnom_jobs_dead_letter_total`, `gnom_job_duration_seconds`
  - `gnom_http_requests_total`, `gnom_http_request_duration_seconds`, DB connection pool wait time
  - (M4+) `gnom_llm_tokens_total{provider,model,direction}`, `gnom_llm_request_duration_seconds`, `gnom_citation_verification_failures_total`.

### Deployment & Operational Topology (Docker-Ready From Milestone 1)
- **Stateless Compute (M1+):** Multi-stage production Dockerfiles (`Dockerfile.backend` with `cargo-chef` caching + minimal non-root runtime image; `Dockerfile.web` standalone Next.js) plus `docker-compose.yml` (dev with Postgres + local OIDC IdP) and `docker-compose.prod.yml` reference stack. Single Rust image runs as two independently scaled service targets:
  - `gnom-api` (`gnom api`): horizontally scaled behind an HTTPS ALB/Ingress.
  - `gnom-worker` (`gnom worker`): independently scaled worker replicas running job polling + cron schedules (with `dedupe_key` preventing duplicate enqueues and graceful `SIGTERM` lease draining).
- **Managed Stateful Infrastructure:** Managed PostgreSQL 16/17 (RDS / Aurora PostgreSQL with Multi-AZ, PITR, automated encrypted backups, and `pg_stat_statements`), backed by Milestone 1 backup/recovery documentation (`BACKUP_AND_RECOVERY.md` + tested `pg_dump`/`pg_restore` drill script) and operational runbooks (`RUNBOOKS.md`). Full cloud-specific ECS/Helm/VPC Terraform IaC and 50-tenant load/chaos certification arrive in Milestone 5.
- **Graceful Degradation Matrix:**

| Failure Mode | System Behavior |
| :--- | :--- |
| Customer AWS IAM role revoked / modified | Account marked `auth_error`, backoff kicks in, admin alerted; historical dashboards remain 100% readable; other tenants/accounts unaffected. |
| AWS API throttling (`ThrottlingException` / `SlowDown`) | AWS SDK adaptive retry + job exponential backoff with jitter; per-account concurrency semaphore prevents noisy-neighbor starvation. |
| Worker crash mid-Parquet ingestion | Transaction rolls back cleanly; staging rows expire; `lease_expires_at` lapses and another worker replays the idempotent manifest job. |
| LLM provider outage or quota exhaustion | AI investigation returns RFC 7807 `503 Service Unavailable`; all deterministic billing, anomaly, and recommendation features continue unaffected. |
| High-volume enterprise CUR (>50M rows/tenant) | Worker streams Parquet in bounded RAM (no OOM); if Postgres query latency degrades, trigger ADR-04 scale-out (DuckDB/DataFusion over Parquet or ClickHouse for raw hourly tier). |
