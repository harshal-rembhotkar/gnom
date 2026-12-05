-- 0002_billing_and_jobs.sql
-- Cloud accounts (STS AssumeRole + ExternalId only), linked accounts, ingestion runs & checkpoints,
-- declarative monthly partitioned cost_daily_facts, API quotas, and durable SKIP LOCKED jobs.

CREATE TABLE cloud_accounts (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('aws', 'gcp', 'azure')),
    display_name TEXT NOT NULL,
    external_account_id TEXT NOT NULL,
    role_arn TEXT NOT NULL,
    external_id TEXT NOT NULL,
    permission_tier TEXT NOT NULL CHECK (permission_tier IN (
        'tier0_billing_ro',
        'tier1_data_exports_ro',
        'tier2_resource_intelligence_ro',
        'tier3_execution_opt_in'
    )),
    has_organizations_access BOOLEAN NOT NULL DEFAULT FALSE,
    export_config JSONB NOT NULL DEFAULT '{}'::jsonb,
    sync_status TEXT NOT NULL CHECK (sync_status IN (
        'pending', 'syncing', 'healthy', 'degraded', 'auth_error'
    )),
    last_error TEXT,
    last_synced_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, provider, external_account_id, role_arn)
);

CREATE INDEX idx_cloud_accounts_tenant_created ON cloud_accounts (tenant_id, created_at DESC);

CREATE TABLE onboarding_intents (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    provider TEXT NOT NULL CHECK (provider IN ('aws', 'gcp', 'azure')),
    external_id TEXT NOT NULL UNIQUE,
    permission_tier TEXT NOT NULL,
    used_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_onboarding_intents_tenant ON onboarding_intents (tenant_id, created_at DESC);

CREATE TABLE linked_accounts (
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    cloud_account_id UUID NOT NULL REFERENCES cloud_accounts(id) ON DELETE CASCADE,
    sub_account_id TEXT NOT NULL,
    account_name TEXT NOT NULL,
    account_email TEXT,
    status TEXT NOT NULL DEFAULT 'ACTIVE',
    discovered_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, cloud_account_id, sub_account_id)
);

CREATE TABLE ingestion_runs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    cloud_account_id UUID NOT NULL REFERENCES cloud_accounts(id) ON DELETE CASCADE,
    source_type TEXT NOT NULL CHECK (source_type IN (
        'aws_cost_explorer', 'aws_focus_1_2', 'aws_cur_2_0'
    )),
    run_kind TEXT NOT NULL CHECK (run_kind IN ('backfill', 'incremental', 'restatement')),
    window_start DATE NOT NULL,
    window_end DATE NOT NULL,
    manifest_etag TEXT,
    status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'failed')),
    reconciliation_status TEXT NOT NULL DEFAULT 'pending' CHECK (reconciliation_status IN (
        'pending', 'verified', 'mismatch', 'incomplete'
    )),
    reconciliation_details JSONB,
    rows_processed BIGINT NOT NULL DEFAULT 0,
    error_message TEXT,
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at TIMESTAMPTZ
);

CREATE INDEX idx_ingestion_runs_account_started
    ON ingestion_runs (tenant_id, cloud_account_id, started_at DESC);

CREATE TABLE ingestion_checkpoints (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    ingestion_run_id UUID NOT NULL REFERENCES ingestion_runs(id) ON DELETE CASCADE,
    cloud_account_id UUID NOT NULL REFERENCES cloud_accounts(id) ON DELETE CASCADE,
    window_start DATE NOT NULL,
    window_end DATE NOT NULL,
    slice_type TEXT NOT NULL CHECK (slice_type IN (
        'account_service', 'service_region', 'charge_category', 'org_total', 'full_line_item'
    )),
    status TEXT NOT NULL CHECK (status IN ('pending', 'committed', 'failed')),
    rows_written BIGINT NOT NULL DEFAULT 0,
    committed_at TIMESTAMPTZ,
    UNIQUE (ingestion_run_id, window_start, window_end, slice_type)
);

CREATE INDEX idx_ingestion_checkpoints_run
    ON ingestion_checkpoints (tenant_id, ingestion_run_id, window_start);

-- Declarative monthly range-partitioned billing fact table from Milestone 1.
CREATE TABLE cost_daily_facts (
    tenant_id UUID NOT NULL,
    cloud_account_id UUID NOT NULL,
    provider TEXT NOT NULL CHECK (provider IN ('aws', 'gcp', 'azure')),
    source_type TEXT NOT NULL CHECK (source_type IN (
        'aws_cost_explorer', 'aws_focus_1_2', 'aws_cur_2_0'
    )),
    slice_type TEXT NOT NULL CHECK (slice_type IN (
        'account_service', 'service_region', 'charge_category', 'org_total', 'full_line_item'
    )),
    usage_date DATE NOT NULL,
    sub_account_id TEXT NOT NULL DEFAULT '',
    service_category TEXT NOT NULL DEFAULT '',
    service_name TEXT NOT NULL DEFAULT '',
    region_id TEXT NOT NULL DEFAULT '',
    charge_category TEXT NOT NULL DEFAULT '',
    currency_code TEXT NOT NULL CHECK (char_length(currency_code) = 3),
    billed_cost NUMERIC(24, 10) NOT NULL,
    effective_cost NUMERIC(24, 10) NOT NULL,
    list_cost NUMERIC(24, 10),
    usage_quantity NUMERIC(24, 10),
    provider_metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    ingestion_run_id UUID NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (
        tenant_id,
        cloud_account_id,
        source_type,
        slice_type,
        usage_date,
        sub_account_id,
        service_name,
        region_id,
        charge_category,
        currency_code
    )
) PARTITION BY RANGE (usage_date);

CREATE INDEX idx_cost_daily_facts_query
    ON cost_daily_facts (tenant_id, slice_type, usage_date, cloud_account_id);

-- Atomic per-account daily API usage table enforcing Cost Explorer request caps.
CREATE TABLE account_daily_api_usage (
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    cloud_account_id UUID NOT NULL REFERENCES cloud_accounts(id) ON DELETE CASCADE,
    usage_date DATE NOT NULL,
    api_name TEXT NOT NULL,
    request_count INTEGER NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, cloud_account_id, usage_date, api_name)
);

-- Durable PostgreSQL job queue (FOR UPDATE SKIP LOCKED + LISTEN/NOTIFY).
CREATE TABLE jobs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    job_type TEXT NOT NULL,
    dedupe_key TEXT,
    payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    traceparent TEXT,
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'succeeded', 'dead_letter')),
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 5,
    run_after TIMESTAMPTZ NOT NULL DEFAULT now(),
    lease_expires_at TIMESTAMPTZ,
    locked_by TEXT,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX uq_jobs_active_dedupe
    ON jobs (dedupe_key)
    WHERE dedupe_key IS NOT NULL AND status IN ('queued', 'running');

CREATE INDEX idx_jobs_claimable
    ON jobs (status, run_after)
    WHERE status IN ('queued', 'running');

CREATE INDEX idx_jobs_tenant_status
    ON jobs (tenant_id, status, created_at DESC);

CREATE OR REPLACE FUNCTION gnom_notify_job_enqueued()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF NEW.status = 'queued' THEN
        PERFORM pg_notify('gnom_jobs_wakeup', NEW.id::text);
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER trg_jobs_notify_insert
    AFTER INSERT ON jobs
    FOR EACH ROW
    EXECUTE FUNCTION gnom_notify_job_enqueued();

-- Partition maintenance function (SECURITY DEFINER so gnom_app worker can trigger maintenance
-- without schema CREATE privileges). Also applies FORCE RLS to each child partition.
CREATE OR REPLACE FUNCTION ensure_cost_daily_facts_partitions(
    p_start_month DATE,
    p_end_month DATE
) RETURNS INTEGER
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
DECLARE
    v_cur DATE := date_trunc('month', p_start_month)::date;
    v_end DATE := date_trunc('month', p_end_month)::date;
    v_next DATE;
    v_part_name TEXT;
    v_created INTEGER := 0;
BEGIN
    WHILE v_cur <= v_end LOOP
        v_next := (v_cur + INTERVAL '1 month')::date;
        v_part_name := format('cost_daily_facts_%s', to_char(v_cur, 'YYYY_MM'));

        IF to_regclass(format('public.%I', v_part_name)) IS NULL THEN
            EXECUTE format(
                'CREATE TABLE %I PARTITION OF cost_daily_facts FOR VALUES FROM (%L) TO (%L)',
                v_part_name,
                v_cur,
                v_next
            );
            EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', v_part_name);
            EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', v_part_name);
            EXECUTE format(
                'CREATE POLICY %I ON %I USING (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid) WITH CHECK (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid)',
                v_part_name || '_rls',
                v_part_name
            );
            EXECUTE format(
                'GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE %I TO gnom_app',
                v_part_name
            );
            v_created := v_created + 1;
        END IF;

        v_cur := v_next;
    END LOOP;

    RETURN v_created;
END;
$$;

-- Enable and FORCE RLS on all billing and job tables.
ALTER TABLE cloud_accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE cloud_accounts FORCE ROW LEVEL SECURITY;
CREATE POLICY cloud_accounts_isolation ON cloud_accounts
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE onboarding_intents ENABLE ROW LEVEL SECURITY;
ALTER TABLE onboarding_intents FORCE ROW LEVEL SECURITY;
CREATE POLICY onboarding_intents_isolation ON onboarding_intents
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE linked_accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE linked_accounts FORCE ROW LEVEL SECURITY;
CREATE POLICY linked_accounts_isolation ON linked_accounts
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE ingestion_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE ingestion_runs FORCE ROW LEVEL SECURITY;
CREATE POLICY ingestion_runs_isolation ON ingestion_runs
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE ingestion_checkpoints ENABLE ROW LEVEL SECURITY;
ALTER TABLE ingestion_checkpoints FORCE ROW LEVEL SECURITY;
CREATE POLICY ingestion_checkpoints_isolation ON ingestion_checkpoints
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE cost_daily_facts ENABLE ROW LEVEL SECURITY;
ALTER TABLE cost_daily_facts FORCE ROW LEVEL SECURITY;
CREATE POLICY cost_daily_facts_isolation ON cost_daily_facts
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE account_daily_api_usage ENABLE ROW LEVEL SECURITY;
ALTER TABLE account_daily_api_usage FORCE ROW LEVEL SECURITY;
CREATE POLICY account_daily_api_usage_isolation ON account_daily_api_usage
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE jobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE jobs FORCE ROW LEVEL SECURITY;
CREATE POLICY jobs_isolation ON jobs
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

-- Pre-create monthly partitions covering 18 months back through 4 months ahead.
SELECT ensure_cost_daily_facts_partitions(
    (date_trunc('month', now()) - INTERVAL '18 months')::date,
    (date_trunc('month', now()) + INTERVAL '4 months')::date
);

-- Narrow SECURITY DEFINER worker claim function:
-- 1. Reclaims stale running leases (dead-lettering jobs that exhausted max_attempts).
-- 2. Claims the next due queued job via FOR UPDATE SKIP LOCKED.
CREATE OR REPLACE FUNCTION gnom_claim_next_job(
    p_worker_id TEXT,
    p_lease_seconds INTEGER
) RETURNS TABLE (
    id UUID,
    tenant_id UUID,
    job_type TEXT,
    dedupe_key TEXT,
    payload JSONB,
    traceparent TEXT,
    status TEXT,
    attempts INTEGER,
    max_attempts INTEGER,
    run_after TIMESTAMPTZ,
    lease_expires_at TIMESTAMPTZ,
    locked_by TEXT,
    last_error TEXT,
    created_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ,
    reclaimed_count INTEGER
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
#variable_conflict use_column
DECLARE
    v_reclaimed INTEGER := 0;
    v_dead INTEGER := 0;
BEGIN
    -- Move expired leases that already hit max_attempts to dead_letter.
    UPDATE jobs
    SET status = 'dead_letter',
        locked_by = NULL,
        lease_expires_at = NULL,
        last_error = COALESCE(last_error, 'worker lease expired after max attempts'),
        updated_at = now()
    WHERE jobs.status = 'running'
      AND jobs.lease_expires_at IS NOT NULL
      AND jobs.lease_expires_at < now()
      AND jobs.attempts >= jobs.max_attempts;
    GET DIAGNOSTICS v_dead = ROW_COUNT;

    -- Re-queue expired leases that still have retries remaining.
    UPDATE jobs
    SET status = 'queued',
        locked_by = NULL,
        lease_expires_at = NULL,
        run_after = now(),
        last_error = COALESCE(last_error, 'worker lease expired; reclaimed'),
        updated_at = now()
    WHERE jobs.status = 'running'
      AND jobs.lease_expires_at IS NOT NULL
      AND jobs.lease_expires_at < now()
      AND jobs.attempts < jobs.max_attempts;
    GET DIAGNOSTICS v_reclaimed = ROW_COUNT;

    RETURN QUERY
    WITH next_job AS (
        SELECT j.id
        FROM jobs j
        WHERE j.status = 'queued'
          AND j.run_after <= now()
        ORDER BY j.run_after ASC, j.created_at ASC
        FOR UPDATE SKIP LOCKED
        LIMIT 1
    )
    UPDATE jobs j
    SET status = 'running',
        attempts = j.attempts + 1,
        locked_by = p_worker_id,
        lease_expires_at = now() + make_interval(secs => p_lease_seconds),
        updated_at = now()
    FROM next_job
    WHERE j.id = next_job.id
    RETURNING
        j.id,
        j.tenant_id,
        j.job_type,
        j.dedupe_key,
        j.payload,
        j.traceparent,
        j.status,
        j.attempts,
        j.max_attempts,
        j.run_after,
        j.lease_expires_at,
        j.locked_by,
        j.last_error,
        j.created_at,
        j.updated_at,
        (v_reclaimed + v_dead) AS reclaimed_count;
END;
$$;

CREATE OR REPLACE FUNCTION gnom_list_active_accounts_for_scheduler()
RETURNS TABLE (
    tenant_id UUID,
    cloud_account_id UUID
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT ca.tenant_id, ca.id
    FROM cloud_accounts ca
    WHERE ca.sync_status IN ('healthy', 'degraded', 'pending')
    ORDER BY ca.last_synced_at ASC NULLS FIRST;
$$;

-- Least-privilege grants to runtime role `gnom_app`.
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE cloud_accounts TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE onboarding_intents TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE linked_accounts TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE ingestion_runs TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE ingestion_checkpoints TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE cost_daily_facts TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE account_daily_api_usage TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE jobs TO gnom_app;

REVOKE ALL ON FUNCTION ensure_cost_daily_facts_partitions(DATE, DATE) FROM PUBLIC;
REVOKE ALL ON FUNCTION gnom_claim_next_job(TEXT, INTEGER) FROM PUBLIC;
REVOKE ALL ON FUNCTION gnom_list_active_accounts_for_scheduler() FROM PUBLIC;

GRANT EXECUTE ON FUNCTION ensure_cost_daily_facts_partitions(DATE, DATE) TO gnom_app;
GRANT EXECUTE ON FUNCTION gnom_claim_next_job(TEXT, INTEGER) TO gnom_app;
GRANT EXECUTE ON FUNCTION gnom_list_active_accounts_for_scheduler() TO gnom_app;
