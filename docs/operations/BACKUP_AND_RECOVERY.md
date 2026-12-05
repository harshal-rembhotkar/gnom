# gnom Database Backup and Recovery Guide

PostgreSQL 17 is the sole authoritative data store for gnom in Milestone 1 (holding tenant identity, RBAC memberships, append-only `audit_logs`, AWS account metadata, monthly partitioned `cost_daily_facts`, ingestion checkpoints, and durable jobs).

---

## 1. Recovery Objectives & Backup Strategy

- **Recommended Production Topology:** Managed PostgreSQL 17 (e.g., Amazon RDS for PostgreSQL 17 / Aurora PostgreSQL 17) with Multi-AZ, automated daily snapshots (35-day retention), and continuous WAL archiving for Point-in-Time Recovery (PITR) to 1-second granularity.
- **Logical Verification Backups:** In addition to storage snapshots/PITR, execute automated logical dumps (`pg_dump --format=custom`) and run restore drills quarterly (and in CI on every PR via `crates/gnom-db/tests/backup_restore_drill.rs`).
- **Encryption:** Enable KMS encryption at rest and `sslmode=verify-full` in transit.

---

## 2. Running a Verified Logical Backup & Restore Drill

Use the repository script [`scripts/verify_backup_restore.sh`](../../scripts/verify_backup_restore.sh) against a source database and an empty target PostgreSQL 17 database:

```bash
export SOURCE_ADMIN_DATABASE_URL="postgres://postgres:<pass>@<source-host>:5432/gnom?sslmode=require"
export TARGET_ADMIN_DATABASE_URL="postgres://postgres:<pass>@<target-host>:5432/gnom_restore_drill?sslmode=require"

./scripts/verify_backup_restore.sh
```

What the drill verifies automatically:
1. Executes `pg_dump --format=custom --no-owner --no-privileges`.
2. Executes `pg_restore --no-owner --clean --if-exists` into the clean target database (restoring parent + all monthly child partitions of `cost_daily_facts`, indexes, triggers, and `SECURITY DEFINER` functions).
3. Verifies bit-for-bit equality of `COUNT(*)`, `SUM(billed_cost)::text`, and `SUM(effective_cost)::text` on `cost_daily_facts` (zero floating-point drift).
4. Verifies `relrowsecurity = true` AND `relforcerowsecurity = true` (`FORCE ROW LEVEL SECURITY`) on all 12 tenant-scoped tables.
5. Verifies `gnom_app` remains strictly `rolsuper = false` and `rolbypassrls = false`.

> **CI Automation:** `crates/gnom-db/tests/backup_restore_drill.rs` runs this exact `pg_dump -Fc` -> `pg_restore` drill automatically during `cargo test --workspace --all-features` and additionally asserts that cross-tenant queries under `gnom_app` remain completely isolated after restore.

---

## 3. Point-in-Time Recovery (PITR) Procedure

1. **Freeze writes:** Scale `gnom-api` and `gnom-worker` replicas to `0` (or place ingress in maintenance mode) to prevent split-brain writes.
2. **Restore cluster:** Trigger RDS/Aurora PITR (or `pgBackRest`/`WAL-G` restore) to the target UTC timestamp into a new PostgreSQL 17 instance.
3. **Verify security invariants before reconnecting traffic:**
   ```sql
   SELECT rolname, rolsuper, rolbypassrls FROM pg_roles WHERE rolname = 'gnom_app';
   -- Must return: gnom_app | f | f

   SELECT relname, relrowsecurity, relforcerowsecurity
   FROM pg_class
   WHERE relname IN ('tenants','cloud_accounts','cost_daily_facts','jobs','audit_logs');
   -- Every row must return: t | t
   ```
4. **Verify partition coverage:**
   ```sql
   SELECT ensure_cost_daily_facts_partitions(
     (date_trunc('month', now()) - INTERVAL '18 months')::date,
     (date_trunc('month', now()) + INTERVAL '4 months')::date
   );
   ```
5. **Re-point secrets & resume:** Update `DATABASE_URL` and `MIGRATION_DATABASE_URL` in your secret manager, run `gnom migrate` (idempotent), then scale `gnom-api` and `gnom-worker` back up.
6. **Reconcile in-flight jobs:** Any `running` job whose worker lease expired during the outage is automatically reclaimed by `gnom_claim_next_job`, resuming from committed `ingestion_checkpoints` without duplicating `cost_daily_facts` rows.
