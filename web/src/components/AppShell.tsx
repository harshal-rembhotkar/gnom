"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState, type FormEvent, type ReactNode } from "react";
import {
  Activity,
  BarChart3,
  Building2,
  Cloud,
  LogIn,
  LogOut,
  ShieldAlert,
} from "lucide-react";
import { apiClient, formatApiError } from "@/lib/api/client";
import {
  beginOidcLogin,
  clearSession,
  getAccessToken,
  getActiveTenantId,
  setActiveTenantId,
} from "@/lib/auth/oidc";

const NAV_ITEMS = [
  { href: "/", label: "Overview", icon: BarChart3 },
  { href: "/explorer", label: "Cost Explorer", icon: Activity },
  { href: "/accounts", label: "AWS Accounts", icon: Cloud },
  { href: "/operations", label: "Operations", icon: ShieldAlert },
];

export function AppShell({ children }: { children: ReactNode }) {
  const pathname = usePathname();
  const queryClient = useQueryClient();
  const [token, setToken] = useState<string | null>(null);
  const [hydrated, setHydrated] = useState(false);
  const [activeTenant, setActiveTenant] = useState<string | null>(null);
  const [orgName, setOrgName] = useState("");
  const [orgSlug, setOrgSlug] = useState("");
  const [loginError, setLoginError] = useState<string | null>(null);

  useEffect(() => {
    setToken(getAccessToken());
    setActiveTenant(getActiveTenantId());
    setHydrated(true);
  }, []);

  const meQuery = useQuery({
    queryKey: ["me", token],
    enabled: Boolean(token),
    queryFn: async () => {
      const { data, error } = await apiClient.GET("/api/v1/me");
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
  });

  useEffect(() => {
    if (!meQuery.data) return;
    const memberships = meQuery.data.memberships;
    if (memberships.length === 0) return;
    const stillValid = memberships.some((m) => m.tenant_id === activeTenant);
    if (!stillValid) {
      const first = memberships[0];
      if (first) {
        setActiveTenantId(first.tenant_id);
        setActiveTenant(first.tenant_id);
        void queryClient.invalidateQueries();
      }
    }
  }, [meQuery.data, activeTenant, queryClient]);

  const createTenantMutation = useMutation({
    mutationFn: async () => {
      const { data, error } = await apiClient.POST("/api/v1/tenants", {
        body: { name: orgName.trim(), slug: orgSlug.trim().toLowerCase() },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
    onSuccess: (tenant) => {
      setActiveTenantId(tenant.id);
      setActiveTenant(tenant.id);
      setOrgName("");
      setOrgSlug("");
      void queryClient.invalidateQueries();
    },
  });

  if (pathname === "/auth/callback") {
    return <>{children}</>;
  }

  if (!hydrated) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-slate-950 text-slate-300">
        Loading gnom...
      </div>
    );
  }

  if (!token) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-slate-950 px-6">
        <div className="w-full max-w-md rounded-xl border border-slate-800 bg-slate-900 p-8 shadow-xl">
          <div className="mb-2 flex items-center gap-2 text-emerald-400">
            <Cloud className="h-6 w-6" />
            <span className="text-xl font-bold tracking-tight text-white">gnom</span>
          </div>
          <p className="mb-6 text-sm text-slate-400">
            Production AWS cloud cost intelligence. Sign in via your configured OIDC identity
            provider (Keycloak in local development).
          </p>
          {loginError && (
            <div className="mb-4 rounded-lg border border-rose-800 bg-rose-950/60 p-3 text-sm text-rose-200">
              {loginError}
            </div>
          )}
          <button
            type="button"
            onClick={() => {
              setLoginError(null);
              void beginOidcLogin().catch((err: unknown) => {
                setLoginError(formatApiError(err));
              });
            }}
            className="flex w-full items-center justify-center gap-2 rounded-lg bg-emerald-500 px-4 py-2.5 text-sm font-semibold text-slate-950 transition hover:bg-emerald-400"
          >
            <LogIn className="h-4 w-4" />
            Sign in with OIDC
          </button>
        </div>
      </div>
    );
  }

  const memberships = meQuery.data?.memberships ?? [];
  const currentMembership = memberships.find((m) => m.tenant_id === activeTenant) ?? memberships[0];

  const handleCreateOrg = (e: FormEvent) => {
    e.preventDefault();
    createTenantMutation.mutate();
  };

  return (
    <div className="min-h-screen bg-slate-950 text-slate-100">
      <header className="border-b border-slate-800 bg-slate-900/80 backdrop-blur">
        <div className="mx-auto flex max-w-7xl items-center justify-between px-6 py-3">
          <div className="flex items-center gap-8">
            <Link href="/" className="flex items-center gap-2 font-bold text-white">
              <Cloud className="h-5 w-5 text-emerald-400" />
              <span>gnom</span>
            </Link>
            <nav className="flex items-center gap-1">
              {NAV_ITEMS.map(({ href, label, icon: Icon }) => {
                const active = pathname === href;
                return (
                  <Link
                    key={href}
                    href={href}
                    className={`flex items-center gap-2 rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      active
                        ? "bg-slate-800 text-emerald-400"
                        : "text-slate-300 hover:bg-slate-800/60 hover:text-white"
                    }`}
                  >
                    <Icon className="h-4 w-4" />
                    {label}
                  </Link>
                );
              })}
            </nav>
          </div>

          <div className="flex items-center gap-4">
            {memberships.length > 0 && (
              <div className="flex items-center gap-2">
                <Building2 className="h-4 w-4 text-slate-400" />
                <select
                  aria-label="Active Organization"
                  value={currentMembership?.tenant_id ?? ""}
                  onChange={(e) => {
                    setActiveTenantId(e.target.value);
                    setActiveTenant(e.target.value);
                    void queryClient.invalidateQueries();
                  }}
                  className="rounded-md border border-slate-700 bg-slate-800 px-2.5 py-1 text-xs text-slate-100"
                >
                  {memberships.map((m) => (
                    <option key={m.tenant_id} value={m.tenant_id}>
                      {m.tenant_name} ({m.role})
                    </option>
                  ))}
                </select>
              </div>
            )}

            <span className="hidden text-xs text-slate-400 sm:inline">
              {meQuery.data?.user.email}
            </span>

            <button
              type="button"
              onClick={() => {
                clearSession();
                setToken(null);
                setActiveTenant(null);
                queryClient.clear();
              }}
              className="flex items-center gap-1.5 rounded-md border border-slate-700 px-2.5 py-1 text-xs text-slate-300 hover:bg-slate-800 hover:text-white"
            >
              <LogOut className="h-3.5 w-3.5" />
              Sign out
            </button>
          </div>
        </div>
      </header>

      <main className="mx-auto max-w-7xl px-6 py-8">
        {meQuery.isLoading ? (
          <div className="rounded-xl border border-slate-800 bg-slate-900 p-8 text-sm text-slate-400">
            Loading organization membership...
          </div>
        ) : meQuery.isError ? (
          <div className="rounded-xl border border-rose-800 bg-rose-950/50 p-6 text-sm text-rose-200">
            Authentication session expired or API unreachable: {meQuery.error.message}
          </div>
        ) : memberships.length === 0 ? (
          <div className="mx-auto max-w-lg rounded-xl border border-slate-800 bg-slate-900 p-8">
            <h1 className="text-xl font-semibold text-white">Create Your Organization</h1>
            <p className="mt-1 text-sm text-slate-400">
              Every AWS account and billing fact in gnom is strictly isolated by PostgreSQL FORCE
              RLS per organization.
            </p>
            <form onSubmit={handleCreateOrg} className="mt-6 space-y-4">
              <div>
                <label className="block text-xs font-medium text-slate-300">
                  Organization Name
                </label>
                <input
                  required
                  minLength={2}
                  value={orgName}
                  onChange={(e) => setOrgName(e.target.value)}
                  placeholder="Acme Engineering"
                  className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-white"
                />
              </div>
              <div>
                <label className="block text-xs font-medium text-slate-300">
                  Organization Slug
                </label>
                <input
                  required
                  minLength={3}
                  pattern="[a-z0-9-]+"
                  value={orgSlug}
                  onChange={(e) => setOrgSlug(e.target.value)}
                  placeholder="acme-engineering"
                  className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-white"
                />
              </div>
              {createTenantMutation.isError && (
                <p className="text-xs text-rose-400">{createTenantMutation.error.message}</p>
              )}
              <button
                type="submit"
                disabled={createTenantMutation.isPending}
                className="w-full rounded-lg bg-emerald-500 px-4 py-2 text-sm font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50"
              >
                {createTenantMutation.isPending ? "Creating..." : "Create Organization"}
              </button>
            </form>
          </div>
        ) : (
          children
        )}
      </main>
    </div>
  );
}
