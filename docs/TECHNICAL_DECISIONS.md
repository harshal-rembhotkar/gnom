# Technical Decisions & Architecture Decision Records — `gnom`

This document records the core technology evaluations, verified framework audits, alternatives considered, and explicit trade-offs for `gnom`. Where a proposed technology introduces unnecessary complexity or production risk (notably **Swarms-RS** and **Redis**), this document presents evidence-backed pushback and reasoned alternatives.

> **Evidence Discipline:** Every claim below explicitly separates **[VERIFIED]** facts (observed directly in source code, crates.io metadata, or AWS documentation as of **2026-12-06**) from **[INFERRED / ASSUMED]** operational projections.

---

## ADR-01: Modular Rust Monolith (Single Multi-Mode Binary) vs. Microservices

**Status:** Approved  
**Decision:** Build a Cargo workspace compiling into a **single deployable Rust binary (`gnom`)** with runtime modes (`gnom api`, `gnom worker`, `gnom migrate`, `gnom all`), enforcing strict compile-time domain boundaries via workspace library crates (`gnom-core`, `gnom-db`, `gnom-aws`, `gnom-cost`, `gnom-api`, `gnom-cli`; adding `gnom-agents` in M4 and `gnom-actions` in M6).

### Alternatives & Trade-Offs

| Option | Pros | Cons | Verdict |
| :--- | :--- | :--- | :--- |
| **Modular Monolith (Single Binary, Multi-Mode)** | Zero inter-service RPC/serde tax; compile-time type safety across cost engine & API; single Docker build (`cargo-chef`); independent horizontal scaling of `api` vs. `worker` pods; trivial local dev (`gnom all`). | Shared release cadence; requires discipline on crate dependency DAG so `aws-sdk-*` doesn't leak into `gnom-cost`. | **Chosen** |
| **Microservices upfront** (Ingestion svc, Cost svc, AI svc, Auth svc) | Independent deploys per team; language heterogeneity per service. | Premature distributed-systems tax (service discovery, contract versioning, distributed transactions, N× CI pipelines, harder debugging) for a v1 team. | Rejected for M1–M5 |
| **Single flat crate (no workspace)** | Fastest initial setup. | Slow incremental recompiles (touching Axum handlers recompiles `aws-sdk-*`); hard to prevent `gnom-agents` from importing write clients or `f64` math. | Rejected |

**Compile-Time Trade-Off Mitigation:** Keep all `aws-sdk-*` crates strictly inside `gnom-aws` and add each AWS service crate only in the milestone that uses it. Use `cargo-chef` + `sccache` in CI so dependency layers stay cached.

---

## ADR-02: Swarms-RS Source Audit & AI Agent Orchestration Strategy

**Status:** Approved — Deferred to Pre-Milestone-4 Gate  
**Decision:** Decouple all AI orchestration behind a `gnom`-owned `AgentRuntime` trait in `gnom-agents` (introduced in **Milestone 4**, not Milestone 1). **Do NOT adopt `swarms-rs` blindly.** Based on a direct source audit of `The-Swarm-Corporation/swarms-rs`, our **recommended default for Milestone 4 (Option A)** is a thin, purpose-built Rust tool-calling loop (~300–400 LOC) over `reqwest` (`rustls`-only) with native provider `tool_use`/`tool_result` turns, SSE streaming, structured JSON schema outputs, exact token accounting, and Postgres step hooks. If `swarms-rs` is retained as a project mandate (**Option B**), it must be strictly contained behind `gnom-agents` using **only** `SwarmsAgent::chat()` (or an internal patched fork) and never `Agent::run()`, `#[tool]`, `SequentialWorkflow`, or `add_*_mcp_server`.

### 2.1 Direct Source Audit of `swarms-rs`

**Audit Target [VERIFIED]:** Cloned `https://github.com/The-Swarm-Corporation/swarms-rs` at `main` HEAD `1ccbfbf` (`2026-11-23`), compared against published crates.io release `swarms-rs 0.3.0` (`2026-09-29`, `swarms-macro 0.2.0`).

#### Verified Metadata & Ecosystem Signals **[VERIFIED]**
- **Toolchain & Edition:** Rust `edition = "2024"`, `rust-version = "1.88"`, `rust-toolchain.toml` specifies `stable` (does **not** require nightly).
- **License Discrepancy:** `swarms-rs/Cargo.toml:8` and root `LICENSE` declare **Apache-2.0**, whereas `swarms-rs/README.md:778` incorrectly claims **MIT**.
- **Adoption & Bus Factor:** As of `2026-12-06`, crates.io reports **531 recent downloads** for `swarms-rs 0.3.0` (compared to `2,526,773` for `rig-core 0.47.2` and `4,013,131` for `async-openai 0.43.0`). Git shortlog shows **62 of ~86 commits** from a single author (`Kye Gomez`). Several fixes (`with_effort`, tool-name validation PR #151) exist only on `main`, not in published `0.3.0`.
- **Dependency Weight & Zero Feature Flags (`swarms-rs/Cargo.toml:14-56`):** Zero optional Cargo features. Adding `swarms-rs` unconditionally pulls:
  - `reqwest 0.12` (`rustls-tls-native-roots`) **AND** `hyper 1.0` + `hyper-util` + `hyper-tls 0.6` (pulls `native-tls` / OpenSSL alongside `rustls` — **dual TLS stacks** in your binary!).
  - `async-openai 0.30.1` (**13 minor versions behind** current `0.43.0`).
  - `rmcp 0.1.5` (SSE + child-process MCP), `petgraph 0.7`, `dashmap 6`, `tabled 0.20`, `env_logger 0.11`, `zstd 0.14.0`, `twox-hash 2.1`, `schemars 0.8`.

#### Verified Useful Capabilities **[VERIFIED]**
| Capability | Source Evidence | Relevance to `gnom` |
| :--- | :--- | :--- |
| **Multi-provider `Model` trait** (`OpenAI`, `Anthropic`, `OpenRouter`, `AnyModel`) | `src/llm/mod.rs`, `src/llm/provider/{openai,anthropic,openrouter,any}.rs` | Useful abstraction concept; `OpenAI::from_url` supports DeepSeek/vLLM/OpenAI-compatible endpoints. |
| **Stateful `Tool` trait (`&self`, `Send + Sync`, async)** | `src/structs/tool.rs:88-106` | Allows tool structs holding `Arc<PgPool>` + `TenantContext` (unlike the `#[tool]` macro). |
| **Concurrent tool call dispatch** | `src/agent/swarms_agent.rs:1125-1171` | Useful for parallel read-only cost queries in a single turn. |
| **Typed tool output capture** | `src/structs/conversation.rs:132-136`, `src/structs/tool.rs:72-74` | `AgentConversation::tool_outputs()` + `ToolCallOutput::result_as::<T>()` keeps structured tool outputs accessible post-run. |
| **Sub-agents, Handoffs & `DAGWorkflow`** | `src/agent/delegation.rs`, `src/structs/graph_workflow.rs` | `DAGWorkflow` uses `petgraph::StableGraph` with cycle detection, conditional edges, and fan-out/fan-in joins. |

#### Verified Critical Production Blockers **[VERIFIED]**
| # | Finding | Exact Code Citation | Production Impact on `gnom` |
| :--- | :--- | :--- | :--- |
| 1 | **Unconditional `println!` to stdout** | `swarms_agent.rs:944-989`, called unconditionally at `1607`, `1625`, `1809` (not gated on `verbose`) | Corrupts structured JSON server logs in production and **risks leaking tenant billing data and tool outputs to stdout**. |
| 2 | **Non-native tool-result protocol in `SwarmsAgent::run()`** | `structs/conversation.rs:385-399`, `swarms_agent.rs:1709-1725` | Despite providers supporting `UserContent::ToolResult`, `Agent::run()` flattens tool outputs as plain-text `Role::Assistant` messages (`[Tool name]: ...\n[Tool result]: ...`), degrading LLM tool-calling reliability. |
| 3 | **`Agent::run()` returns full transcript, not final answer** | `swarms_agent.rs:1801-1811` (`short_memory...to_string()`) | Output includes `Timestamp(millis): ...` lines and raw intermediate tool dumps; unusable directly as a clean API response. |
| 4 | **No streaming, no structured JSON output schema, no token usage reporting** | `swarms_agent.rs:1101-1120` discards `raw_response`; `anthropic.rs:626-636` has private `#[allow(dead_code)]` `AnthropicUsage`; `anthropic.rs:759-770` buffers entire body despite doc line 11 claiming "Streaming Support" | Blocks SSE streaming to Next.js, blocks strict JSON schema enforcement for `InvestigationReport`, and blocks per-tenant LLM token/cost budgeting. |
| 5 | **No HTTP request timeouts** | `openai.rs:123-129`, `anthropic.rs:473-479` | Hung LLM connections stall worker tasks indefinitely unless externally wrapped in `tokio::time::timeout`. |
| 6 | **`#[tool]` macro cannot capture state** | `swarms-macro/src/tool.rs:505-528` (fork of `rig-tool-macro 0.5.0`) | Generates unit struct `pub struct FooTool;` + `pub static`; cannot hold `PgPool` or `TenantId`. |
| 7 | **Unbounded `short_memory` keyed by task string** | `structs/conversation.rs:28`, `swarms_agent.rs:1439` | Sharing a `SwarmsAgent` across requests leaks memory indefinitely and **causes cross-tenant conversation corruption** if two tenants ask the same question concurrently. |
| 8 | **Loop-termination footguns** | `structs/agent.rs:231`, `swarms_agent.rs:1503-1765` | `max_loops` defaults to `1` (tool call on loop 0 never gets synthesized); for `max_loops > 1`, plain-text replies do not stop the loop unless `TaskEvaluator` (enabled by default) or stop words match—otherwise synthetic `"Now, you are in loop 2 of N..."` prompts fire. |
| 9 | **Panics in MCP loaders & silent tool drops** | `swarms_agent.rs:511-532`, `585-593` (`.expect()`/`.unwrap()`); `363-369` logs error on invalid tool name instead of returning `Result` | Unhandled panics crash Tokio tasks in a multi-tenant server. |
| 10 | **Forced local-disk writes & `unimplemented!()` LTM** | `sequential_workflow.rs:75, 114-122` unconditionally writes `./temp/sequential_workflow/metadata/*.json`; `swarms_agent.rs:1871-1873` (`unimplemented!()`) | Breaks read-only container root filesystems; no pluggable Postgres persistence trait. |
| 11 | **Placeholder human-in-the-loop** | `structs/rearrange.rs:555-561` (`if agent_name == "H" { continue; }`) | No real approval or pause/resume capability; `gnom` must build its own state machine (M6). |
| 12 | **Minor API polish issues** | `structs/agent.rs:101` (`save_sate_path` typo); `swarms-rs/src/logging.rs` uses `env_logger` + `log` alongside `tracing` | Reflects early-stage pre-1.0 maturity. |

### 2.2 Options Comparison for Milestone 4

| Option | Pros | Cons | Recommendation |
| :--- | :--- | :--- | :--- |
| **Option A: Thin Native Rust Agent Loop** (~300–400 LOC over `reqwest` + `serde_json` behind `AgentRuntime`) | 100% native OpenAI & Anthropic `tool_use`/`tool_result` protocol; real SSE streaming; structured JSON schema outputs; exact `input_tokens`/`output_tokens` metering; zero stdout `println!`; per-step Postgres audit hooks; pure `rustls` (no OpenSSL); zero upstream bus-factor risk. | Must maintain ~150 LOC per LLM provider adapter (Anthropic Messages API + OpenAI Chat/Responses API) and write simple `futures::join_all` fan-out for specialist agents. | **Recommended for Production** |
| **Option B: Contained `SwarmsRsAdapter`** (wrap ONLY `SwarmsAgent::chat()` inside `gnom`'s loop, or internal patched fork) | Honors initial Swarms-RS preference; reuses `Model` trait + `Tool` trait + concurrent tool dispatch while bypassing `Agent::run()`'s `println!`, fake tool-result formatting, and `TaskEvaluator` loops. | Still pulls dual TLS (`hyper-tls` + `reqwest`), outdated `async-openai 0.30.1`, `rmcp`, `tabled`; still lacks streaming & direct `AnthropicUsage` fields without wrapping `Model`; upstream churn risk. | Viable fallback if Swarms-RS is strictly required |
| **Option C: `rig-core` (`0.47.x`)** | Much higher ecosystem adoption (~2.53M recent downloads, actively maintained — note `swarms-macro` itself forked `rig-tool-macro`). | **[INFERRED — not deep-audited in this phase]** Still introduces pre-1.0 framework coupling; would require its own source audit before Milestone 4. | Optional benchmark at Pre-M4 Gate |

**Decision Gate:** Because Milestones 1–3 build the deterministic AWS billing, anomaly, and resource foundation with **zero LLM dependencies**, we defer the final Option A vs. Option B lock-in until the **Pre-Milestone-4 Gate**—at which point we can re-check if `swarms-rs` has resolved blockers #1–#5 upstream.

---

## ADR-03: Hybrid AWS Billing Ingestion (Cost Explorer + FOCUS 1.2 / CUR 2.0)

**Status:** Approved  
**Decision:** Implement a **two-tier hybrid ingestion model**:
- **Milestone 1:** AWS Cost Explorer (`GetCostAndUsage`) daily batch ingestion cached in PostgreSQL, split into explicit non-overlapping `slice_type` views (`account_service`, `service_region`, `charge_category`, `org_total`) with monthly transactional checkpoints and **M1 intra-source reconciliation**.
- **Milestone 2:** AWS Data Exports S3 Parquet ingestion supporting **FOCUS 1.2 (`FOCUS_1_2_AWS`) as primary** and **CUR 2.0 (`COST_AND_USAGE_REPORT`) as secondary adapter**, normalized into `gnom`'s FOCUS-aligned schema with cross-source & `InvoiceId` reconciliation.

### Verified AWS Constraints **[VERIFIED]**
- **Cost Explorer API:** `$0.01 per API request` (even against primary billing views); refreshes at least once every 24h; 14-month daily/monthly lookback available immediately; **hard limit of at most 2 `GroupBy` dimensions per call** (preventing cheap arbitrary 3-way `Account × Service × Region` queries without N× calls); hourly granularity capped at **14 days** (`ValidationException` beyond 14 days) with `$0.00000033`/usage-record fee and **EC2-only** hourly resource granularity; no `InvoiceId` mapping.
- **AWS Data Exports (`FOCUS_1_2_AWS`):** 60 columns (57 FinOps FOCUS 1.2 standard + `x_Discounts`, `x_Operation`, `x_ServiceCode`), Parquet to S3, free export delivery (only S3 storage + GET pennies), includes `ResourceId`, `Tags`, `InvoiceId`, `CapacityReservationId`, `EffectiveCost`, `BilledCost`, `ContractedCost`, `ListCost`. Does **not** backfill prior months automatically when newly created.
- **Billing Restatements:** Active month updates daily; closed prior billing periods can be restated for up to ~2 weeks after month-end (typically finalizing around days 4–5, with rare later adjustments).

### M1 Modeling Note (`slice_type` & Reconciliation)
Because Cost Explorer caps `GroupBy` at 2 dimensions, storing `(LINKED_ACCOUNT, SERVICE)` and `(SERVICE, REGION)` rows in the same table without a discriminator would double-count totals. Milestone 1 persists an explicit `slice_type` key on `cost_daily_facts`, restricts every query to a single `slice_type`, and reconciles `SUM(account_service) == SUM(service_region) == org_total` (`< $0.0001` tolerance) after every committed window. Arbitrary 3-way+ cross-filtering and `InvoiceId` reconciliation unlock cleanly in Milestone 2 on the same partitioned schema.

### Trade-Off Matrix

| Strategy | Day-1 Time to Value | Resource-Level & Split Costs | Cost at Scale | Multi-Cloud Alignment |
| :--- | :--- | :--- | :--- | :--- |
| **Cost Explorer Only** | Minutes (14-month backfill) | Poor (no durable resource IDs, max 2 `GroupBy`) | High if queried live (`$0.01/req`) | Low (AWS-specific) |
| **CUR / FOCUS Only** | Slow (requires S3 + Data Export setup; empty history on Day 1) | Excellent (hourly, resource IDs, tags, EKS/ECS split) | Very low (S3 GETs) | High (FOCUS 1.2 standard) |
| **Hybrid: CE (M1) + FOCUS 1.2 / CUR 2.0 (M2)** | **Minutes** (instant 12-month history via batched CE) | **Excellent** once Tier 1 export is attached | **Low** (CE strictly batched in worker: ~$0.50–$2/acct/mo; S3 pennies) | **High** (FOCUS 1.2 canonical schema) |

---

## ADR-04: PostgreSQL + Partitioned Rollups (SQLx) vs. Dedicated OLAP Store Upfront

**Status:** Approved  
**Decision:** Use **PostgreSQL 16/17** with **SQLx (`0.9.1`, compile-time checked queries via `SQLX_OFFLINE=true`)**, declarative **monthly range partitioning on `usage_date` starting in Milestone 1** (`cost_daily_facts` partitioned from Day 1, paired with an automated partition-ensuring job so Milestone 2 adds FOCUS 1.2 / CUR 2.0 and partitioned `cost_resource_daily` with **zero table-rewrite migrations**). Do **not** deploy ClickHouse, Snowflake, or Redshift in Milestones 1–4.

### Reasoning & Trade-Offs
- **Why Postgres first:** One ACID database handles tenants, RBAC, RLS isolation, accounts, jobs, anomalies, recommendations, audit trails, and cost rollups. Operational simplicity is huge—one backup/PITR pipeline, one connection pool, transactional consistency between `ingestion_runs` and billing slices.
- **Avoiding the Postgres OLAP Trap:** Never blindly ingest raw hourly CUR Parquet line items (which can reach 50M–500M rows/month for large enterprises) directly into unpartitioned Postgres tables. Instead:
  1. Stream-parse Parquet in `gnom-worker` using `parquet 60.x` / Arrow in bounded row-group batches.
  2. Roll up deterministically into daily service/account/region/tag/resource facts in monthly Postgres partitions (typically **20×–100× row reduction** vs. raw hourly line items!).
  3. Keep raw Parquet files in S3 as the immutable archive.
- **Explicit Scale-Out Trigger:** Revisit adding an analytical side-path (**embedded DuckDB / DataFusion querying S3 Parquet** for ad-hoc hourly drill-downs, or **ClickHouse** for raw hourly storage) **only when** any tenant exceeds **~50M active rollup rows** or p95 analytical query latency breaches **500ms** despite proper partitioning and indexing. Because `gnom-cost` encapsulates all queries behind repository traits, this scale-out requires zero API or frontend rewrites.

---

## ADR-05: Postgres-Backed Job Queue vs. Redis

**Status:** Approved — Defer Redis for M1–M3  
**Decision:** **Omit Redis in Milestones 1–3.** Run all background ingestion, anomaly detection, resource sync, and webhook jobs on a **PostgreSQL-backed job queue** (`jobs` table using `SELECT ... FOR UPDATE SKIP LOCKED` + `LISTEN/NOTIFY` + unique `dedupe_key` + `lease_expires_at` heartbeats + per-tenant concurrency caps).

### M1 Rate-Limiting Trade-Off Without Redis
Deferring Redis means API HTTP rate limiting in M1–M3 uses **per-replica in-memory token buckets** (`tower_governor 0.8` / `governor 0.10`). Under `N` API replicas, effective burst allowance scales by `N` and resets on pod restart. To ensure this never creates a cost or abuse gap:
1. Configure per-replica HTTP limits conservatively (`target_limit / replica_count`).
2. Enforce **hard quotas on expensive AWS/worker operations atomically in PostgreSQL** (`max_ce_requests_per_account_per_day`, `max_concurrent_sync_jobs_per_tenant`, `Idempotency-Key` deduplication).
3. Keep the rate-limiter behind a small trait so Redis distributed counters can drop in transparently in M5 if replica count grows beyond 2–3 pods.

### Why We Challenge Adding Redis Upfront
1. **Workload Fit:** `gnom`'s background jobs are moderate-volume (tens to thousands/hour), long-running (seconds to minutes for S3 Parquet parsing), and durability-critical—not 100k msg/sec ephemeral pub/sub.
2. **Transactional Atomicity:** Enqueuing an `initial_backfill` job in the exact same SQL transaction as `INSERT INTO cloud_accounts` eliminates dual-write failure modes (no orphaned accounts without jobs, no ghost jobs for rolled-back accounts).
3. **Zero Extra Stateful Infrastructure:** Eliminates Redis hosting, TLS/AUTH configuration, persistence tuning (AOF/RDB), memory eviction edge cases, and failover monitoring during early milestones.

### Postgres Queue Implementation Comparison

| Option | Pros | Cons | Verdict |
| :--- | :--- | :--- | :--- |
| **Purpose-built SQLx `jobs` table (`SKIP LOCKED` + `LISTEN/NOTIFY`)** (~250 LOC in `gnom-db`) | First-class `dedupe_key` (prevents concurrent ingestion of same account/period), native `tenant_id` fairness quotas, zero framework lock-in, directly joinable with `ingestion_runs` in SQL, full SQLx compile-time checks. | Small amount of worker loop code to test thoroughly (lease renewal, graceful shutdown, jittered backoff). | **Chosen** |
| **`apalis` (`1.3.0`) + `apalis-postgres`** | Ergonomic Tower middleware (retries, timeouts, tracing); supports swapping to Redis later. | Extra abstraction layer; custom per-tenant concurrency caps and `dedupe_key` upserts tied to `ingestion_runs` require working around framework tables. | Viable alternative |
| **`sqlxmq`** | Strong transactional checkpointing & ordered channels on SQLx. | Heavier SQL schema conventions; smaller community than `apalis`. | Rejected |
| **Redis + Worker** | Sub-millisecond queue latency; built-in ephemeral TTL cache & pub/sub. | Separate stateful cluster; no ACID transactions with Postgres; premature ops burden in M1–M3. | **Deferred to M4–M5+** |

### Explicit Triggers to Introduce Redis Later
Introduce Redis (behind small `Cache` / `EventBus` traits) **only when** one of these concrete triggers occurs:
1. Running `>= 2` `gnom-api` replicas requiring shared SSE pub/sub fan-out for live AI investigation streaming (M4/M5) — note Postgres `LISTEN/NOTIFY` also handles modest multi-replica SSE fan-out before Redis is needed!
2. Multi-replica distributed API rate limiting where per-instance rate limits are insufficient.
3. Measured Postgres CPU saturation from repeated identical dashboard reads that cannot be solved via rollup indexes or short HTTP cache headers.

---

## ADR-06: Axum + `utoipa` OpenAPI Codegen + Next.js Frontend

**Status:** Approved  
**Decision:** Use **Axum `0.8.9`** + **`tower-http 0.7.1`** with **`utoipa 6.0.0` + `utoipa-axum 0.3.0`** generating an OpenAPI 3.1 contract, paired with a **Next.js (App Router, strict TypeScript)** frontend consuming auto-generated types (`openapi-typescript` + `openapi-fetch`). Enforce production API hardening from Milestone 1: **`validator 0.21.0`** input validation, cursor pagination, `Idempotency-Key` persistence, **`tower_governor 0.8.0`** rate limits, request timeouts & body caps, and RFC 7807 `application/problem+json` errors.

### Trade-Offs
- **REST + OpenAPI vs. GraphQL:** FinOps dashboards benefit from predictable, cacheable, heavily-indexed endpoints (`/api/v1/costs/summary`, `/api/v1/costs/breakdown`, `/api/v1/anomalies`) rather than arbitrary nested GraphQL queries that risk N+1 explosions and complex authorization rules. OpenAPI codegen gives end-to-end Rust → TypeScript type safety in CI without GraphQL schema overhead.
- **Next.js vs. Rust Frontend (Leptos/Dioxus):** Data-dense financial dashboards require mature charting ecosystems (ECharts/Recharts/Tremor), accessible data tables (TanStack Table), and fast UI iteration. Next.js is strictly a presentation layer—zero financial math or DB credentials.

---

## ADR-07: Cross-Account AWS STS `AssumeRole` + `ExternalId` (Tiered Read-Only)

**Status:** Approved  
**Decision:** Mandate **AWS STS `AssumeRole`** (`aws_config::sts::AssumeRoleProvider`) with a unique, `gnom`-generated 256-bit **`ExternalId`** per customer connection, structured into **4 opt-in permission tiers** (Tier 0–2 Read-Only; Tier 3 separate Execution Role in M6).

### Trade-Offs
- **Why never static IAM keys:** Static keys violate enterprise security reviews, never auto-rotate, require secret custody at rest, and drastically increase breach blast radius.
- **Why tiered policies instead of `ReadOnlyAccess`:** AWS's managed `ReadOnlyAccess` policy grants `s3:GetObject` on **every bucket** in the customer's account (potentially exposing customer PII/production data!). Tier 1 scopes `s3:GetObject` strictly to the single declared billing export bucket/prefix, dramatically speeding up customer security sign-off.
- **Credential Caching:** Reuse a shared `SdkConfig` + pooled HTTP client and cache per-connection `AssumeRoleProvider` instances in a bounded LRU cache so STS rate limits aren't hit while ensuring revoked roles fail quickly once short-lived sessions expire (15–60 min).

---

## ADR-08: Exact Fixed-Point Financial Arithmetic (`Decimal` / `NUMERIC`)

**Status:** Approved  
**Decision:** Represent all currency amounts, unit prices, usage quantities, and savings estimates using **`rust_decimal::Decimal` (`1.43.0`)** in Rust and **`NUMERIC(24, 10)`** in PostgreSQL (supporting up to 14 integer digits and 10 fractional digits—sufficient for sub-micro-cent AWS Lambda/S3 request unit prices and billion-dollar enterprise rollups). Persist ISO 4217 `currency_code` on every row and explicitly forbid silent summation across mismatched currencies in M1.

### Trade-Offs
- **vs. `f64` (IEEE 754 floating point):** `f64` introduces binary rounding drift (`0.1 + 0.2 != 0.3`) that compounds across millions of CUR rows, breaking penny-exact reconciliation against AWS invoices and destroying FinOps credibility.
- **vs. `i64` micro-cents:** AWS unit prices frequently have 8–10 decimal places (e.g., `$0.00000033` per usage record or `$0.0000002` per Lambda request); fixed `10^-6` integer scaling loses precision on high-volume micro-metered SKUs.
- **Cost:** `rust_decimal` / Postgres `NUMERIC` is slightly slower and wider (16 bytes) than `f64`, which is negligible compared to network/disk I/O in ingestion and pre-aggregated rollup queries.

---

## ADR-09: Multi-Tenant Data Isolation (Postgres RLS + Explicit Predicates)

**Status:** Approved  
**Decision:** Shared PostgreSQL database with **Row-Level Security (`FORCE ROW LEVEL SECURITY`)** enforced on every tenant table using transaction-local `set_config('app.current_tenant_id', $1, true)` under a non-superuser role (`gnom_app`), **combined with** explicit `WHERE tenant_id = $1` in every SQLx query.

### Alternatives & Trade-Offs
- **Database-per-Tenant:** Strongest physical isolation, but creates severe connection-pooling overhead, migration orchestration complexity across N databases, and high baseline RDS cost for small tenants. (Can be offered later as an Enterprise Dedicated Tier without changing app code.)
- **Schema-per-Tenant:** Still suffers from painful migration fan-out across N schemas and Postgres catalog bloat past a few hundred tenants.
- **Shared Tables + RLS + Explicit Predicates:** Scales smoothly to thousands of tenants, keeps migrations atomic, and ensures even a developer bug omitting `WHERE tenant_id = $1` fails closed at the database engine layer.

---

## ADR-10: Observability, Docker Deployment & Operational Documentation (Milestone 1 Foundation)

**Status:** Approved — Delivered in Milestone 1  
**Decision:** Build production telemetry, containerized deployment, backup/recovery documentation, and operational runbooks directly into **Milestone 1** (rather than deferring basic instrumentation to Milestone 5):
- **Telemetry (M1):** Structured JSON logs (`tracing` + `tracing-subscriber`), OpenTelemetry OTLP distributed tracing (`opentelemetry 0.33.1`, `opentelemetry_sdk 0.33.1`, `opentelemetry-otlp 0.33.1`, `tracing-opentelemetry 0.34.0`) propagating `traceparent` across `API → Postgres job → Worker → AWS SDK`, Prometheus `/metrics` (`metrics 0.25.1`, `metrics-exporter-prometheus 0.19.0`) on an internal admin port, plus `/healthz` and `/readyz` probes.
- **Deployment & Operations (M1):** Multi-stage non-root Dockerfiles (`Dockerfile.backend` with `cargo-chef` + `Dockerfile.web`), `docker-compose.yml` (dev with Postgres + containerized OIDC IdP), `docker-compose.prod.yml` reference deployment, deployment guide (`DEPLOYMENT.md`), database backup/recovery guide (`BACKUP_AND_RECOVERY.md` with RPO/RTO & tested `pg_dump`/`pg_restore` drill script), and troubleshooting runbooks (`RUNBOOKS.md`).
- **Deferred to M5:** Full cloud-specific VPC/EKS/ECS Terraform & Helm IaC, prebuilt Grafana alert-rule packs, and 50-tenant load/chaos certification (which require M2–M4 workloads to benchmark meaningfully).

---

## ADR-11: Production Authentication (External OIDC/JWKS + Internal RBAC) & Secret Management

**Status:** Approved — Delivered in Milestone 1  
**Decision:** Authenticate users via **standards-based OIDC/JWT validation** (`jsonwebtoken 12.0.0`, RS256/ES256, cached JWKS rotation, strict `iss`/`aud`/`exp`/`nbf` validation) mapped to internal PostgreSQL `users`, `tenants`, and `tenant_memberships` RBAC tables (`viewer`, `engineer`, `finops_admin`, `org_admin`). Wrap all sensitive config values in **`secrecy::SecretString` (`0.10.3`)** with fail-fast startup validation.

### Alternatives & Trade-Offs

| Option | Pros | Cons | Verdict |
| :--- | :--- | :--- | :--- |
| **External OIDC/JWKS + Internal Postgres RBAC + Containerized Local OIDC (Keycloak/Dex) in Dev** | Production-grade auth from Day 1; compatible with Clerk, Auth0, Keycloak, Okta, Cognito; zero password storage/MFA/reset liability; identical JWT validation path in dev and prod (zero `DISABLE_AUTH` backdoors). | Requires configuring an OIDC issuer URL in deployment env (trivial via provided local OIDC container in `docker-compose.yml`). | **Chosen** |
| **Custom email/password + session auth built from scratch** | Self-contained with zero external IdP. | Large security surface area (password hashing, MFA, brute-force lockouts, email verification, token rotation, SSO migration later). | Rejected |
| **Header-based "dev auth bypass" flag (`DISABLE_AUTH=true`)** | Fastest local prototyping. | High risk of misconfiguration leaking into staging/prod; leaves real JWT/JWKS code paths untested during M1 development. | **Explicitly Forbidden in Release Builds** |
