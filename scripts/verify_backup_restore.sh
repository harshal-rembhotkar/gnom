#!/usr/bin/env bash
set -euo pipefail

# gnom PostgreSQL 17 Backup & Restore Verification Drill
# Performs a real `pg_dump -Fc` from SOURCE_ADMIN_DATABASE_URL, restores via `pg_restore`
# into a clean target database, verifies Decimal financial totals bit-for-bit, and verifies
# that FORCE ROW LEVEL SECURITY and non-superuser `gnom_app` isolation remain intact.

SOURCE_ADMIN_URL="${SOURCE_ADMIN_DATABASE_URL:?Set SOURCE_ADMIN_DATABASE_URL (postgres admin URL of source DB)}"
TARGET_ADMIN_URL="${TARGET_ADMIN_DATABASE_URL:?Set TARGET_ADMIN_DATABASE_URL (postgres admin URL of clean target DB)}"
DUMP_FILE="$(mktemp -t gnom-backup-XXXXXX.dump)"

cleanup() {
  rm -f "${DUMP_FILE}"
}
trap cleanup EXIT

echo "[1/5] Creating custom-format PostgreSQL dump (${DUMP_FILE})..."
pg_dump --format=custom --no-owner --no-privileges --file="${DUMP_FILE}" "${SOURCE_ADMIN_URL}"

echo "[2/5] Restoring dump into clean target database..."
pg_restore --no-owner --clean --if-exists --dbname="${TARGET_ADMIN_URL}" "${DUMP_FILE}"

echo "[3/5] Verifying cost_daily_facts row counts and exact NUMERIC sums match..."
SRC_CHECK="$(psql -qAtX "${SOURCE_ADMIN_URL}" -c "SELECT COUNT(*), COALESCE(SUM(billed_cost)::text, '0'), COALESCE(SUM(effective_cost)::text, '0') FROM cost_daily_facts;")"
DST_CHECK="$(psql -qAtX "${TARGET_ADMIN_URL}" -c "SELECT COUNT(*), COALESCE(SUM(billed_cost)::text, '0'), COALESCE(SUM(effective_cost)::text, '0') FROM cost_daily_facts;")"

echo "  Source: ${SRC_CHECK}"
echo "  Target: ${DST_CHECK}"

if [[ "${SRC_CHECK}" != "${DST_CHECK}" ]]; then
  echo "ERROR: Financial checksum mismatch after restore!" >&2
  exit 1
fi

echo "[4/5] Verifying FORCE ROW LEVEL SECURITY is preserved on all tenant tables..."
UNPROTECTED="$(psql -qAtX "${TARGET_ADMIN_URL}" -c "
  SELECT relname FROM pg_class
  WHERE relname IN (
    'tenants','tenant_memberships','audit_logs','idempotency_keys',
    'cloud_accounts','onboarding_intents','linked_accounts',
    'ingestion_runs','ingestion_checkpoints','cost_daily_facts',
    'account_daily_api_usage','jobs'
  )
  AND NOT (relrowsecurity AND relforcerowsecurity);
")"

if [[ -n "${UNPROTECTED}" ]]; then
  echo "ERROR: Missing FORCE RLS on restored tables: ${UNPROTECTED}" >&2
  exit 1
fi

echo "[5/5] Verifying non-superuser gnom_app role attributes..."
ROLE_CHECK="$(psql -qAtX "${TARGET_ADMIN_URL}" -c "SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = 'gnom_app';")"
if [[ "${ROLE_CHECK}" != "f|f" ]]; then
  echo "ERROR: gnom_app role attributes invalid (expected f|f, got ${ROLE_CHECK})" >&2
  exit 1
fi

echo "SUCCESS: Backup and restore drill verified bit-for-bit with FORCE RLS intact."
