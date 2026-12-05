# Product Specification — `gnom`

---

## 1. Product Vision & Problem Statement

Engineering and FinOps teams running production workloads on AWS face a persistent operational gap:

1. **Billing data is opaque and slow to reconcile.** AWS Cost Explorer lacks durable resource-level detail beyond 14 days (and charges per API call), while raw Cost and Usage Reports (CUR 2.0 / FOCUS 1.2) require custom data pipelines, careful restatement handling, and explicit separation of Unblended vs. Amortized/Effective costs.
2. **Spend anomalies surface too late.** Teams frequently discover runaway NAT Gateway data transfer, misconfigured autoscaling groups, or unattached storage weeks later on the monthly invoice.
3. **Optimization advice lacks engineering credibility.** Generic savings dashboards double-count overlapping recommendations, ignore utilization context, or quote list prices instead of effective rates—causing engineers to ignore them.
4. **Root-cause investigation is manual and repetitive.** Answering *"Why did us-east-1 spend jump 38% yesterday?"* requires cross-referencing billing exports, resource inventory, tags, and CloudWatch metrics across multiple AWS accounts.

**`gnom`** is a production-grade, AI-assisted cloud cost intelligence and optimization platform starting with AWS and modeled on the open **FinOps FOCUS 1.2** specification for future multi-cloud expansion. It combines a **deterministic financial calculation engine** with **read-only, evidence-grounded AI investigation agents**—and, in a strictly opt-in later phase, human-approved optimization execution.

---

## 2. Target Personas & Jobs-to-be-Done

| Persona | Primary Goals | Key Questions `gnom` Must Answer |
| :--- | :--- | :--- |
| **Platform / SRE Engineer** | Keep infrastructure efficient without risking production availability; investigate unexpected spikes quickly. | *"Which specific resources and usage types caused yesterday's $1,400 EC2/NAT spike, and is it still ongoing?"* |
| **FinOps / Cloud Economist** | Reconcile monthly cloud spend accurately, track commitment (RI/SP) efficiency, drive tag hygiene, and report showback by team. | *"What is our Effective (Amortized) spend MTD vs. forecast by business unit, and how much spend is untagged?"* |
| **Engineering Manager / VP Eng** | Understand team unit costs, prioritize engineering time on high-ROI savings, and prevent budget surprises. | *"What are the top 5 low-risk, high-confidence savings opportunities for my team this sprint?"* |
| **Security & IAM Reviewer** | Approve onboarding `gnom` with minimal blast radius and verifiable tenant isolation. | *"What exact read-only IAM actions does `gnom` require? Does it enforce `ExternalId`? Can any AI agent mutate our AWS account?"* |

---

## 3. Core Product Principles & Non-Negotiable Invariants

1. **Deterministic Financial Truth:** Every dollar figure, percentage delta, forecast, anomaly impact, and savings estimate is computed deterministically in Rust and PostgreSQL using exact fixed-point decimals (`rust_decimal::Decimal` / SQL `NUMERIC`). **AI agents are never the source of truth for billing numbers.**
2. **Read-Only AWS Access by Default:** All initial milestones operate exclusively with least-privilege, read-only IAM roles assumed via AWS STS `AssumeRole` with a mandatory per-tenant `ExternalId`. Static IAM access keys are forbidden in production.
3. **No Silent or Destructive Mutations:** `gnom` never performs automatic or destructive resource changes. Any future execution capability (Milestone 6) is strictly opt-in, requires a separate narrow customer IAM role, mandates dry-run validation and explicit human approval, and starts with reversible or IaC/PR-based changes.
4. **Explicit Cost Basis Transparency:** Every chart, table, API response, and AI citation explicitly declares its cost basis (**Unblended / Billed**, **Amortized / Effective**, or **Net Amortized**), currency, and data freshness timestamp.
5. **Evidence-Backed Intelligence:** Every anomaly, optimization recommendation, and AI investigation claim links directly to underlying verifiable evidence (billing line-item aggregations, CloudWatch metric snapshots, pricing assumptions, or tool-call audit records).
6. **AWS-First, Multi-Cloud Ready:** AWS is the sole provider in initial releases, but canonical domain models and billing schemas align with **FinOps FOCUS 1.2** so GCP and Azure connectors can plug into the same engine without schema rewrites.
7. **Production-Ready From Milestone 1:** `gnom` defers *product capabilities* across milestones, never foundational engineering quality. Security, multi-tenant RLS isolation, financial exactness, durable job recovery, observability, CI quality gates, Docker deployment, and operational runbooks are mandatory in Milestone 1—no prototype shortcuts or planned foundational rewrites.

### Production Engineering Bar (M1) vs. Deferred Product Capabilities (M2–M6)

| Category | Scope |
| :--- | :--- |
| **Mandatory in Milestone 1 (Production Foundation)** | Production OIDC/JWT auth & Organizations/RBAC; PostgreSQL `FORCE ROW LEVEL SECURITY`; least-privilege AWS STS `AssumeRole` + `ExternalId`; declarative monthly partitioned billing storage; durable PostgreSQL `FOR UPDATE SKIP LOCKED` jobs with checkpoints & crash recovery; real AWS Cost Explorer backfill & incremental sync; exact `Decimal` cost engine + intra-source reconciliation; versioned Axum REST + OpenAPI 3.1 APIs with pagination, input validation, rate limits, retries & RFC 7807 errors; real-data Next.js dashboard; structured JSON logging, OpenTelemetry traces, Prometheus `/metrics`, `/healthz`/`/readyz`; CI quality gates; Docker deployment; config & secret management; database backup/recovery docs; operational runbooks. |
| **Deferred Product Capabilities (Milestones 2–6)** | **M2:** AWS Data Exports S3 Parquet (FOCUS 1.2 / CUR 2.0), resource-level drill-down, arbitrary multi-dimensional slicing, tag allocation, and `InvoiceId` cross-source reconciliation. **M3:** Statistical anomaly detection, AWS Cost Anomaly Detection import, Cost Optimization Hub / Compute Optimizer / CloudWatch resource intelligence & optimization rules. **M4:** Grounded read-only AI investigation agents (post Pre-Milestone-4 runtime gate). **M5:** Enterprise showback/budgets, full cloud VPC/EKS/Helm IaC, Grafana alert packs & 50-tenant load/chaos certification. **M6:** Opt-in human-approved controlled execution plane. |

---

## 4. Functional Scope by Capability Area

### 4.1 AWS Account Onboarding & Organization Discovery
- Connect either a standalone AWS account or an AWS Organizations Management/Delegated Admin account via cross-account IAM Role ARN + `gnom`-generated cryptographically random `ExternalId`.
- Provide ready-to-deploy **Terraform** and **CloudFormation** onboarding templates for each permission tier.
- Automatically verify STS `AssumeRole` connectivity and probe required read-only permissions on connection and on a recurring schedule.
- Discover linked member accounts via `organizations:ListAccounts` (when authorized) and map friendly account names and OU metadata.
- Surface per-account sync health (`pending`, `syncing`, `healthy`, `degraded`, `auth_error`), last successful sync timestamp, data freshness lag, and actionable remediation messages when permissions drift or a role is revoked.

### 4.2 Cost Visibility & Deterministic Analytics
- **Executive Overview (M1+):** Month-to-date (MTD) spend, end-of-month (EOM) linear/seasonal forecast, period-over-period comparisons (DoD, WoW, MoM), and top cost movers (services, accounts, regions). Every response carries explicit `cost_basis`, `currency_code`, `source_type`, `data_as_of`, and `reconciliation_status` metadata.
- **Multi-Dimensional Drill-Down:**
  - **Milestone 1 (AWS Cost Explorer daily slices):** Slice and filter spend by **Account × Service**, **Service × Region**, and **Charge Category** (`Usage`, `Tax`, `Credit`, `Refund`, `Purchase`, `Discount`) with `Unblended (Billed)` and `Amortized (Effective)` cost basis toggle. Because AWS Cost Explorer enforces a 2-dimension `GroupBy` limit per request, arbitrary 3-way+ cross-filtering (`Account × Service × Region` simultaneously) is explicitly disclosed as unlocking in Milestone 2.
  - **Milestone 2 (FOCUS 1.2 / CUR 2.0 S3 Parquet):** Adds arbitrary multi-dimensional cross-filtering, `ResourceId`, `SkuMeter` / `x_Operation`, `Net Amortized` & `ListCost` / Effective Savings Rate, and AWS Cost Allocation Tags (including **untagged spend** percentage and dollar totals).
- **Currency Integrity (M1+):** `currency_code` (ISO 4217) is persisted on every financial row. Milestone 1 supports single billing currency per AWS payer account and explicitly refuses to silently sum mixed currencies.
- **Reconciliation Reporting:**
  - **Milestone 1 (Intra-Source Reconciliation):** Verifies after every Cost Explorer sync window that `SUM(account_service slice) == SUM(service_region slice) == ungrouped org_total` (tolerance `< $0.0001`), catching pagination truncation or partial ingestion bugs.
  - **Milestone 2 (Cross-Source & Invoice Reconciliation):** Automated check comparing ingested FOCUS 1.2 / CUR 2.0 `BilledCost` totals against AWS Cost Explorer / `InvoiceId` totals, flagging variance above `0.01%`.
- **Exports (M1+):** Deterministic CSV and JSON exports of any filtered cost view.

### 4.3 Cost Anomaly Detection & Alerting
- **Dual-Layer Detection:**
  - Ingest native **AWS Cost Anomaly Detection** (`ce:GetAnomalies`) findings and root causes.
  - Run `gnom`'s own deterministic statistical detector on daily time series (per account, service, region, and usage type) using trailing seasonal baselines (day-of-week adjusted) and robust dispersion (Median Absolute Deviation / modified Z-score + EWMA).
- **Anti-Fatigue Thresholds:** Configurable minimum absolute dollar impact (e.g., `>= $50/day`), minimum percentage deviation (e.g., `>= 25%`), and statistical significance threshold so tiny percentage jumps (`$0.05 -> $1.00`) do not page engineers.
- **Triage Workflow:** Lifecycle states (`open`, `acknowledged`, `investigating`, `resolved`, `false_positive`), assignee, notes, and feedback loop for suppression rules.
- **Alert Routing:** Signed outbound webhooks and Slack notifications with direct links to the anomaly detail and one-click AI investigation trigger.

### 4.4 Resource Intelligence & Optimization Recommendations
- **Read-Only Resource & Utilization Collection:** Combine billing line items with AWS Cost Optimization Hub (`ListRecommendations`), Compute Optimizer, EC2/RDS/EBS/ELB/NAT metadata, resource tags, and 14-day CloudWatch utilization summaries (p50/p95 CPU, memory when available, network, IOPS, active connections).
- **Initial High-ROI Deterministic Rules:**
  - Unattached EBS volumes (`available` state exceeding configurable age threshold)
  - Orphaned EBS snapshots (deleted source volume/AMI older than retention threshold)
  - Unassociated Elastic IPs
  - Idle Application/Network Load Balancers (zero active connections or zero healthy targets over 14 days)
  - Overprovisioned or idle EC2 instances and RDS DB instances
  - Storage and compute generation upgrades (`gp2` → `gp3` EBS volumes, older EC2/RDS instance families)
  - High NAT Gateway data-processing charges missing S3/DynamoDB VPC Gateway Endpoints
- **Savings Integrity & Deduplication:** Deduplicate overlapping recommendations on the same resource (e.g., do not sum both "rightsize" and "terminate idle" savings on one EC2 instance), label savings basis (effective vs. list), attach a `confidence_score` based on observation completeness, and classify `risk_level` (`low`, `medium`, `high`) and `effort`.
- **Lifecycle Tracking:** `open`, `accepted`, `dismissed` (with reason), `snoozed`, `implemented`, and `verified_savings` (comparing post-change billing against baseline).

### 4.5 AI Cost Investigation Workspace (Milestone 4)
- **Entry Points:**
  - Natural-language engineering questions scoped to the tenant (e.g., *"Why did staging RDS spend increase 45% this week?"*).
  - One-click or automatic root-cause triage for high-severity anomalies.
- **Grounded Execution:** Agents operate exclusively through typed, tenant-scoped read-only tools backed by `gnom`'s deterministic APIs (`get_cost_breakdown`, `get_cost_delta_drivers`, `get_anomaly_details`, `get_resource_utilization`, `list_recommendations`, `get_tag_coverage`).
- **Structured Output Contract:** Every investigation produces a structured report containing:
  - Executive summary
  - Ranked hypotheses with supporting vs. contradicting signals
  - **Mandatory `EvidenceRef` citations** mapping every dollar amount and resource ID to a specific deterministic tool-call output ID
  - Suggested next steps / linked recommendations
  - Expandable audit trail (tools invoked, parameters, timestamps, token usage, model used)
- **Live Progress:** Real-time step updates streamed via Server-Sent Events (SSE) to the Next.js UI.

### 4.6 Human Approval & Controlled Execution (Future — Milestone 6)
- **Strict Opt-In:** Disabled by default for all tenants; requires explicit opt-in and provisioning of a **separate, narrowly scoped execution IAM role** with tag-based ABAC guardrails (e.g., `aws:ResourceTag/gnom:managed = true`).
- **Approval State Machine:** `Proposed` → `DryRunValidated` → `PendingApproval` → `Approved` (cryptographic plan hash + expiry TTL + RBAC `finops_admin` check, optional two-person approval for medium/high risk) → `Executing` → `Succeeded` / `Failed` / `RolledBack` → `SavingsVerified`.
- **Safe Action Progression:**
  1. IaC / GitOps PR generation (Terraform patch / GitHub PR) — zero AWS write permissions required.
  2. Non-destructive metadata & in-place efficiency upgrades (resource tagging, `gp2` → `gp3` EBS volume modification).
  3. Reversible cleanup with safety nets (snapshot-before-delete with retention hold, never blind termination).

---

## 5. Explicit Non-Goals (Initial Releases: Milestones 1–4)

To prevent scope creep and operational bloat, the following are explicitly **out of scope** for initial releases:

- **Real-time / per-second cloud billing:** AWS billing feeds refresh at most every 8–24 hours; `gnom` does not claim real-time cost metering.
- **Automatic or unattended resource modifications:** No autonomous remediation or destructive actions in Milestones 1–5.
- **GCP and Azure ingestion connectors in M1–M3:** Schema and traits accommodate them, but implementation waits until AWS intelligence is production-proven.
- **Arbitrary tenant-authored SQL / custom BI builder:** Exposing raw SQL execution introduces security, RLS bypass, and query-DoS risks; structured filter/group-by APIs cover engineering and FinOps workflows.
- **In-cluster Kubernetes DaemonSet / Prometheus agent:** Container cost allocation starts by consuming AWS **Split Cost Allocation Data** from CUR 2.0 rather than requiring customers to install cluster agents.
- **Multi-currency accounting & FX ledger conversions in M1:** M1 assumes single billing currency per AWS payer account (typically USD) while storing `currency_code` on every row for future multi-currency support.

---

## 6. Non-Functional Requirements & SLO Targets

| Dimension | Requirement / Target |
| :--- | :--- |
| **Financial Accuracy** | Exact fixed-point arithmetic (`Decimal` / `NUMERIC(24,10)`); zero `f64` in financial aggregation paths; M1 intra-source slice reconciliation variance `< $0.0001`; M2 cross-source FOCUS/CUR reconciliation variance `< 0.01%`; explicit rejection of silent cross-currency summation. |
| **Authentication & Authorization (M1+)** | Production OIDC/JWT validation (JWKS rotation, `iss`/`aud`/`exp`/`nbf` checks) mapped to internal organization RBAC (`viewer`, `engineer`, `finops_admin`, `org_admin`). Zero `DISABLE_AUTH` bypass backdoors in release builds. |
| **Data Freshness** | Cost Explorer daily sync completes within 2 hours of schedule; FOCUS 1.2 / CUR 2.0 ingestion completes within 6 hours of new S3 `manifest.json` delivery (target `< 15 min` for typical <10M-row exports). |
| **API Latency & Reliability (M1+)** | Dashboard aggregation queries (`GET /api/v1/costs/*`): p95 `< 300ms`, p99 `< 800ms` backed by partitioned daily rollups (zero synchronous AWS API calls on read paths). Cursor pagination, input validation, rate limits, request timeouts, `Idempotency-Key` support, and RFC 7807 errors on all endpoints. |
| **Multi-Tenant Isolation (M1+)** | PostgreSQL `FORCE ROW LEVEL SECURITY` on all tenant tables (under non-superuser `gnom_app`) + explicit `tenant_id` query predicates + per-tenant `ExternalId` + isolated per-request AI agent instances (M4). Zero cross-tenant read/write possible. |
| **Observability (M1+)** | Structured JSON logging (`tracing`), OpenTelemetry OTLP distributed tracing across API → Postgres job → Worker → AWS SDK, Prometheus `/metrics` endpoint, and `/healthz` + `/readyz` probes from Milestone 1. |
| **Config, Secrets & Operations (M1+)** | Fail-fast typed startup configuration, secret redaction (`secrecy`), TLS 1.2+ everywhere, STS short-lived tokens in memory only, Docker-based deployment documentation, database backup/recovery guide (with RPO/RTO & restore drill), and operational troubleshooting runbooks from Milestone 1. |
| **Security & Compliance** | Immutable audit logs for account changes, approvals, and AI tool calls; prompt-injection sanitization on untrusted AWS tags/resource names (M4). |
| **Availability & Graceful Degradation** | API availability target `99.9%`. LLM provider outages or customer AWS role revocations must **never** degrade deterministic dashboard reads for healthy data. |
| **AI Cost Control (M4+)** | Per-investigation hard caps on tool calls, LLM loop iterations, wall-clock timeout, and per-tenant monthly token budget. |

---

## 7. Core End-to-End User Flows

### Flow A: Fast Onboarding (Milestone 1 → Milestone 2)
1. Admin signs in via OIDC, creates an organization workspace in `gnom`, and receives a unique 256-bit `ExternalId` plus Tier 0 Read-Only IAM Terraform/CloudFormation templates.
2. Admin deploys the IAM role in AWS and submits the Role ARN to `gnom` (validated and idempotent).
3. `gnom` assumes the role via STS (`ExternalId`), calls `sts:GetCallerIdentity`, probes Tier 0 permissions, discovers linked accounts (when authorized), and atomically enqueues a checkpointed 12-month Cost Explorer backfill job.
4. Worker ingests monthly checkpoints into partitioned daily tables, verifies M1 intra-source reconciliation (`SUM(account_service) == SUM(service_region) == org_total`), and populates the Spend Overview dashboard within minutes.
5. (M2) Admin optionally deploys the Tier 1 template creating an AWS Data Export (`FOCUS_1_2_AWS` Parquet to S3) to unlock resource-level spend, arbitrary multi-dimensional slicing, full tag allocation, and `InvoiceId` reconciliation.

### Flow B: Anomaly → Grounded AI Investigation (Milestone 3 → Milestone 4)
1. Daily ingestion updates billing facts and runs the deterministic anomaly detector.
2. Detector flags a `+$640/day (+72%, 6.1 MAD)` spike in `AmazonEC2 / NatGateway-Bytes` in account `prod-core (us-east-1)` and posts a Slack alert.
3. Engineer opens the anomaly in `gnom` and clicks **Investigate with AI**.
4. Investigation runner invokes read-only deterministic tools (`get_cost_delta_drivers`, `get_cur_top_skus`, `get_resource_utilization`, `list_recommendations`) and streams progress via SSE.
5. UI renders a structured report pinpointing two NAT Gateways (`nat-0a1b...`, `nat-0c2d...`) processing S3 traffic without a VPC Gateway Endpoint, citing exact tool-call IDs and linking a deterministic recommendation (`Est. savings: $1,820/mo, Low Risk`).

### Flow C: Recommendation Triage → Savings Verification (Milestone 3 → Milestone 6)
1. Engineer reviews prioritized recommendations filtered by `team:payments` and `risk:low`.
2. Engineer inspects metric evidence (e.g., EBS volume `vol-09f...` unattached for 42 days, `$84.20/mo` effective cost) and either implements manually (M3) or submits an approval plan / Terraform PR (M6).
3. `gnom` monitors subsequent billing periods and transitions the recommendation to `verified_savings` once resource cost drops as predicted.
