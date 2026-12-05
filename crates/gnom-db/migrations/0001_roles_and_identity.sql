-- 0001_roles_and_identity.sql
-- Sets up the non-superuser runtime role `gnom_app` (NOBYPASSRLS), identity/tenant tables,
-- FORCE ROW LEVEL SECURITY, immutable audit_logs, and idempotency_keys.

DO $$
BEGIN
    CREATE ROLE gnom_app LOGIN PASSWORD 'gnom_app_dev_password'
        NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOBYPASSRLS;
EXCEPTION
    WHEN duplicate_object THEN
        ALTER ROLE gnom_app NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOBYPASSRLS;
END
$$;

GRANT USAGE ON SCHEMA public TO gnom_app;

CREATE TABLE tenants (
    id UUID PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    settings JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE users (
    id UUID PRIMARY KEY,
    oidc_subject TEXT NOT NULL UNIQUE,
    email TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE tenant_memberships (
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('viewer', 'engineer', 'finops_admin', 'org_admin')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, user_id)
);

CREATE INDEX idx_tenant_memberships_user ON tenant_memberships (user_id);

CREATE TABLE audit_logs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    actor_user_id UUID REFERENCES users(id) ON DELETE SET NULL,
    action TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT,
    metadata JSONB NOT NULL DEFAULT '{}'::jsonb,
    request_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX idx_audit_logs_tenant_created ON audit_logs (tenant_id, created_at DESC);

CREATE TABLE idempotency_keys (
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    response_status INTEGER NOT NULL,
    response_body JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, key)
);

CREATE INDEX idx_idempotency_keys_expires ON idempotency_keys (expires_at);

-- Enable and FORCE Row-Level Security on all tenant-scoped tables.
ALTER TABLE tenants ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenants FORCE ROW LEVEL SECURITY;
CREATE POLICY tenants_isolation ON tenants
    USING (id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE tenant_memberships ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_memberships FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_memberships_isolation ON tenant_memberships
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE audit_logs ENABLE ROW LEVEL SECURITY;
ALTER TABLE audit_logs FORCE ROW LEVEL SECURITY;
CREATE POLICY audit_logs_isolation ON audit_logs
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

ALTER TABLE idempotency_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE idempotency_keys FORCE ROW LEVEL SECURITY;
CREATE POLICY idempotency_keys_isolation ON idempotency_keys
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

-- Narrow SECURITY DEFINER helpers for OIDC identity resolution and tenant creation
-- without granting BYPASSRLS to gnom_app.
CREATE OR REPLACE FUNCTION gnom_upsert_user(
    p_id UUID,
    p_oidc_subject TEXT,
    p_email TEXT,
    p_display_name TEXT
) RETURNS TABLE (
    id UUID,
    oidc_subject TEXT,
    email TEXT,
    display_name TEXT,
    created_at TIMESTAMPTZ
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
#variable_conflict use_column
BEGIN
    RETURN QUERY
    INSERT INTO users (id, oidc_subject, email, display_name)
    VALUES (p_id, p_oidc_subject, p_email, p_display_name)
    ON CONFLICT (oidc_subject) DO UPDATE
        SET email = EXCLUDED.email,
            display_name = EXCLUDED.display_name,
            updated_at = now()
    RETURNING users.id, users.oidc_subject, users.email, users.display_name, users.created_at;
END;
$$;

CREATE OR REPLACE FUNCTION gnom_list_user_tenants(p_oidc_subject TEXT)
RETURNS TABLE (
    tenant_id UUID,
    tenant_slug TEXT,
    tenant_name TEXT,
    user_id UUID,
    role TEXT
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT tm.tenant_id, t.slug, t.name, tm.user_id, tm.role
    FROM users u
    JOIN tenant_memberships tm ON tm.user_id = u.id
    JOIN tenants t ON t.id = tm.tenant_id
    WHERE u.oidc_subject = p_oidc_subject
    ORDER BY t.created_at ASC;
$$;

CREATE OR REPLACE FUNCTION gnom_resolve_membership(
    p_oidc_subject TEXT,
    p_tenant_id UUID
) RETURNS TABLE (
    tenant_id UUID,
    tenant_slug TEXT,
    tenant_name TEXT,
    user_id UUID,
    role TEXT
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT tm.tenant_id, t.slug, t.name, tm.user_id, tm.role
    FROM users u
    JOIN tenant_memberships tm ON tm.user_id = u.id
    JOIN tenants t ON t.id = tm.tenant_id
    WHERE u.oidc_subject = p_oidc_subject
      AND tm.tenant_id = p_tenant_id;
$$;

CREATE OR REPLACE FUNCTION gnom_create_tenant_with_admin(
    p_tenant_id UUID,
    p_slug TEXT,
    p_name TEXT,
    p_user_id UUID
) RETURNS TABLE (
    id UUID,
    slug TEXT,
    name TEXT,
    created_at TIMESTAMPTZ
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
#variable_conflict use_column
BEGIN
    INSERT INTO tenants (id, slug, name)
    VALUES (p_tenant_id, p_slug, p_name);

    INSERT INTO tenant_memberships (tenant_id, user_id, role)
    VALUES (p_tenant_id, p_user_id, 'org_admin');

    RETURN QUERY
    SELECT t.id, t.slug, t.name, t.created_at
    FROM tenants t
    WHERE t.id = p_tenant_id;
END;
$$;

-- Least-privilege grants to runtime role `gnom_app`.
GRANT SELECT, UPDATE ON TABLE tenants TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE tenant_memberships TO gnom_app;
-- audit_logs is append-only (no UPDATE or DELETE granted).
GRANT SELECT, INSERT ON TABLE audit_logs TO gnom_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE idempotency_keys TO gnom_app;

REVOKE ALL ON FUNCTION gnom_upsert_user(UUID, TEXT, TEXT, TEXT) FROM PUBLIC;
REVOKE ALL ON FUNCTION gnom_list_user_tenants(TEXT) FROM PUBLIC;
REVOKE ALL ON FUNCTION gnom_resolve_membership(TEXT, UUID) FROM PUBLIC;
REVOKE ALL ON FUNCTION gnom_create_tenant_with_admin(UUID, TEXT, TEXT, UUID) FROM PUBLIC;

GRANT EXECUTE ON FUNCTION gnom_upsert_user(UUID, TEXT, TEXT, TEXT) TO gnom_app;
GRANT EXECUTE ON FUNCTION gnom_list_user_tenants(TEXT) TO gnom_app;
GRANT EXECUTE ON FUNCTION gnom_resolve_membership(TEXT, UUID) TO gnom_app;
GRANT EXECUTE ON FUNCTION gnom_create_tenant_with_admin(UUID, TEXT, TEXT, UUID) TO gnom_app;
