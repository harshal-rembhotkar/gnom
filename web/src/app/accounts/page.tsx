"use client";

import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Copy, Plus, RefreshCw, ShieldCheck, Wrench } from "lucide-react";
import { apiClient, formatApiError, type Schemas } from "@/lib/api/client";

function StatusBadge({ status }: { status: Schemas["SyncStatus"] }) {
  const map: Record<Schemas["SyncStatus"], string> = {
    healthy: "border-emerald-700/60 bg-emerald-950/60 text-emerald-300",
    syncing: "border-sky-700/60 bg-sky-950/60 text-sky-300",
    pending: "border-slate-700 bg-slate-800 text-slate-300",
    degraded: "border-amber-700/60 bg-amber-950/60 text-amber-300",
    auth_error: "border-rose-700/60 bg-rose-950/60 text-rose-300",
  };
  return (
    <span className={`rounded-full border px-2.5 py-0.5 text-xs font-medium ${map[status]}`}>
      {status}
    </span>
  );
}

export default function AccountsPage() {
  const queryClient = useQueryClient();
  const [intent, setIntent] = useState<Schemas["OnboardingIntentResponse"] | null>(null);
  const [templateTab, setTemplateTab] = useState<"terraform" | "cloudformation">("terraform");
  const [copied, setCopied] = useState(false);
  const [displayName, setDisplayName] = useState("");
  const [roleArn, setRoleArn] = useState("");
  const [selectedAccountId, setSelectedAccountId] = useState<string | null>(null);
  const [actionBanner, setActionBanner] = useState<string | null>(null);

  const accountsQuery = useQuery({
    queryKey: ["accounts"],
    queryFn: async () => {
      const { data, error } = await apiClient.GET("/api/v1/accounts", {
        params: { query: { limit: 100 } },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
  });

  const detailQuery = useQuery({
    queryKey: ["account-detail", selectedAccountId],
    enabled: Boolean(selectedAccountId),
    queryFn: async () => {
      const { data, error } = await apiClient.GET("/api/v1/accounts/{id}", {
        params: { path: { id: selectedAccountId ?? "" } },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
  });

  const createIntentMutation = useMutation({
    mutationFn: async () => {
      const { data, error } = await apiClient.POST("/api/v1/accounts/onboarding-intent");
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
    onSuccess: (data) => {
      setIntent(data);
      setActionBanner(null);
    },
  });

  const connectAccountMutation = useMutation({
    mutationFn: async () => {
      if (!intent) throw new Error("Generate an onboarding intent first");
      const idemKey = `connect-${crypto.randomUUID()}`;
      const { data, error } = await apiClient.POST("/api/v1/accounts", {
        headers: { "Idempotency-Key": idemKey },
        body: {
          intent_id: intent.intent_id,
          display_name: displayName.trim(),
          role_arn: roleArn.trim(),
        },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
    onSuccess: (res) => {
      setIntent(null);
      setDisplayName("");
      setRoleArn("");
      setSelectedAccountId(res.account.id);
      setActionBanner(
        `Connected ${res.account.display_name} (${res.account.external_account_id}) and enqueued 12-month Cost Explorer backfill.`,
      );
      void queryClient.invalidateQueries({ queryKey: ["accounts"] });
    },
  });

  const testConnectionMutation = useMutation({
    mutationFn: async (id: string) => {
      const { data, error } = await apiClient.POST("/api/v1/accounts/{id}/test-connection", {
        params: { path: { id } },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
    onSuccess: (res) => {
      setActionBanner(
        `Connection verified for ${res.probe.aws_account_id} (Organizations access: ${res.probe.has_organizations ? "yes" : "standalone"}).`,
      );
      void queryClient.invalidateQueries({ queryKey: ["accounts"] });
      void queryClient.invalidateQueries({ queryKey: ["account-detail"] });
    },
  });

  const triggerSyncMutation = useMutation({
    mutationFn: async (id: string) => {
      const { data, error } = await apiClient.POST("/api/v1/accounts/{id}/sync", {
        params: { path: { id } },
        headers: { "Idempotency-Key": `sync-${crypto.randomUUID()}` },
        body: { mode: "incremental" },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
    onSuccess: (res) => {
      setActionBanner(
        res.deduplicated
          ? "A sync job is already queued or running for this account."
          : "Incremental billing sync job enqueued.",
      );
      void queryClient.invalidateQueries({ queryKey: ["account-detail"] });
    },
  });

  const handleCopy = async (text: string) => {
    await navigator.clipboard.writeText(text);
    setCopied(true);
    setTimeout(() => setCopied(false), 1800);
  };

  const handleConnectSubmit = (e: FormEvent) => {
    e.preventDefault();
    connectAccountMutation.mutate();
  };

  return (
    <div className="space-y-8">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div>
          <h1 className="text-2xl font-bold text-white">AWS Accounts & Onboarding</h1>
          <p className="mt-1 text-sm text-slate-400">
            Least-privilege Tier 0 read-only IAM onboarding using STS AssumeRole and mandatory
            256-bit ExternalId. Static AWS keys are never accepted or stored.
          </p>
        </div>

        <button
          type="button"
          onClick={() => createIntentMutation.mutate()}
          disabled={createIntentMutation.isPending}
          className="inline-flex items-center gap-2 rounded-lg bg-emerald-500 px-4 py-2 text-sm font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50"
        >
          <Plus className="h-4 w-4" />
          {createIntentMutation.isPending ? "Generating..." : "Connect AWS Account"}
        </button>
      </div>

      {actionBanner && (
        <div className="rounded-xl border border-emerald-700/60 bg-emerald-950/50 p-4 text-sm text-emerald-200">
          {actionBanner}
        </div>
      )}

      {(createIntentMutation.isError ||
        testConnectionMutation.isError ||
        triggerSyncMutation.isError) && (
        <div className="rounded-xl border border-rose-800 bg-rose-950/40 p-4 text-sm text-rose-200">
          {createIntentMutation.error?.message ??
            testConnectionMutation.error?.message ??
            triggerSyncMutation.error?.message}
        </div>
      )}

      {intent && (
        <div className="rounded-xl border border-emerald-800/60 bg-slate-900 p-6 space-y-5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="text-lg font-semibold text-white">
                Step 1: Deploy Read-Only Tier 0 IAM Role
              </h2>
              <p className="text-xs text-slate-400">
                Generated 256-bit ExternalId:{" "}
                <code className="rounded bg-slate-950 px-1.5 py-0.5 text-emerald-300">
                  {intent.templates.external_id}
                </code>
              </p>
            </div>
            <div className="flex gap-2">
              <button
                type="button"
                onClick={() => setTemplateTab("terraform")}
                className={`rounded-md px-3 py-1 text-xs font-medium ${
                  templateTab === "terraform"
                    ? "bg-emerald-500 text-slate-950"
                    : "bg-slate-800 text-slate-300"
                }`}
              >
                Terraform HCL
              </button>
              <button
                type="button"
                onClick={() => setTemplateTab("cloudformation")}
                className={`rounded-md px-3 py-1 text-xs font-medium ${
                  templateTab === "cloudformation"
                    ? "bg-emerald-500 text-slate-950"
                    : "bg-slate-800 text-slate-300"
                }`}
              >
                CloudFormation YAML
              </button>
              <button
                type="button"
                onClick={() =>
                  void handleCopy(
                    templateTab === "terraform"
                      ? intent.templates.terraform_hcl
                      : intent.templates.cloudformation_yaml,
                  )
                }
                className="inline-flex items-center gap-1 rounded-md border border-slate-700 px-3 py-1 text-xs text-slate-200 hover:bg-slate-800"
              >
                {copied ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                {copied ? "Copied" : "Copy"}
              </button>
            </div>
          </div>

          <pre className="max-h-72 overflow-auto rounded-lg border border-slate-800 bg-slate-950 p-4 text-xs text-slate-300">
            {templateTab === "terraform"
              ? intent.templates.terraform_hcl
              : intent.templates.cloudformation_yaml}
          </pre>

          <form onSubmit={handleConnectSubmit} className="space-y-4 border-t border-slate-800 pt-4">
            <h3 className="text-sm font-semibold text-white">
              Step 2: Verify & Connect Role ARN
            </h3>
            <div className="grid gap-4 md:grid-cols-2">
              <div>
                <label className="block text-xs text-slate-400">Account Display Name</label>
                <input
                  required
                  minLength={2}
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                  placeholder="AWS Production Payer"
                  className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 text-sm text-white"
                />
              </div>
              <div>
                <label className="block text-xs text-slate-400">IAM Role ARN</label>
                <input
                  required
                  value={roleArn}
                  onChange={(e) => setRoleArn(e.target.value)}
                  placeholder="arn:aws:iam::123456789012:role/gnom-billing-readonly"
                  className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-3 py-2 font-mono text-sm text-white"
                />
              </div>
            </div>
            {connectAccountMutation.isError && (
              <p className="text-xs text-rose-400">{connectAccountMutation.error.message}</p>
            )}
            <div className="flex gap-3">
              <button
                type="submit"
                disabled={connectAccountMutation.isPending}
                className="rounded-lg bg-emerald-500 px-4 py-2 text-sm font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50"
              >
                {connectAccountMutation.isPending
                  ? "Verifying STS & Cost Explorer..."
                  : "Verify & Connect Account"}
              </button>
              <button
                type="button"
                onClick={() => setIntent(null)}
                className="rounded-lg border border-slate-700 px-4 py-2 text-sm text-slate-300 hover:bg-slate-800"
              >
                Cancel
              </button>
            </div>
          </form>
        </div>
      )}

      <div className="overflow-hidden rounded-xl border border-slate-800 bg-slate-900">
        <table className="w-full text-left text-sm">
          <thead className="border-b border-slate-800 bg-slate-950/60 text-xs uppercase text-slate-400">
            <tr>
              <th className="px-6 py-3">Account</th>
              <th className="px-6 py-3">AWS ID</th>
              <th className="px-6 py-3">Status</th>
              <th className="px-6 py-3">Last Synced</th>
              <th className="px-6 py-3 text-right">Actions</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-800/80">
            {accountsQuery.isLoading ? (
              <tr>
                <td colSpan={5} className="px-6 py-8 text-center text-slate-400">
                  Loading accounts...
                </td>
              </tr>
            ) : (accountsQuery.data?.items.length ?? 0) === 0 ? (
              <tr>
                <td colSpan={5} className="px-6 py-8 text-center text-slate-400">
                  No AWS accounts connected yet. Click &ldquo;Connect AWS Account&rdquo; above.
                </td>
              </tr>
            ) : (
              (accountsQuery.data?.items ?? []).map((acct) => (
                <tr key={acct.id} className="hover:bg-slate-800/40">
                  <td className="px-6 py-4">
                    <button
                      type="button"
                      onClick={() =>
                        setSelectedAccountId(selectedAccountId === acct.id ? null : acct.id)
                      }
                      className="text-left font-medium text-white hover:text-emerald-400"
                    >
                      {acct.display_name}
                    </button>
                    <div className="font-mono text-xs text-slate-500">{acct.role_arn}</div>
                    {acct.last_error && (
                      <div className="mt-1 text-xs text-rose-400">{acct.last_error}</div>
                    )}
                  </td>
                  <td className="px-6 py-4 font-mono text-xs text-slate-300">
                    {acct.external_account_id}
                  </td>
                  <td className="px-6 py-4">
                    <StatusBadge status={acct.sync_status} />
                  </td>
                  <td className="px-6 py-4 text-xs text-slate-400">
                    {acct.last_synced_at
                      ? new Date(acct.last_synced_at).toLocaleString()
                      : "Pending"}
                  </td>
                  <td className="px-6 py-4 text-right">
                    <div className="inline-flex gap-2">
                      <button
                        type="button"
                        onClick={() => testConnectionMutation.mutate(acct.id)}
                        className="inline-flex items-center gap-1 rounded-md border border-slate-700 px-2.5 py-1 text-xs text-slate-200 hover:bg-slate-800"
                      >
                        <ShieldCheck className="h-3.5 w-3.5 text-emerald-400" />
                        Test
                      </button>
                      <button
                        type="button"
                        onClick={() => triggerSyncMutation.mutate(acct.id)}
                        className="inline-flex items-center gap-1 rounded-md border border-slate-700 px-2.5 py-1 text-xs text-slate-200 hover:bg-slate-800"
                      >
                        <RefreshCw className="h-3.5 w-3.5 text-sky-400" />
                        Sync
                      </button>
                      <button
                        type="button"
                        onClick={() =>
                          setSelectedAccountId(selectedAccountId === acct.id ? null : acct.id)
                        }
                        className="inline-flex items-center gap-1 rounded-md border border-slate-700 px-2.5 py-1 text-xs text-slate-300 hover:bg-slate-800"
                      >
                        <Wrench className="h-3.5 w-3.5" />
                        History
                      </button>
                    </div>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>

      {selectedAccountId && detailQuery.data && (
        <div className="grid gap-6 md:grid-cols-2">
          <div className="rounded-xl border border-slate-800 bg-slate-900 p-5">
            <h3 className="text-sm font-semibold text-white">
              Discovered Linked Accounts ({detailQuery.data.linked_accounts.length})
            </h3>
            <div className="mt-3 space-y-2 text-xs">
              {detailQuery.data.linked_accounts.length === 0 ? (
                <p className="text-slate-400">Standalone account or no Organizations access.</p>
              ) : (
                detailQuery.data.linked_accounts.map((la) => (
                  <div
                    key={la.sub_account_id}
                    className="flex items-center justify-between border-b border-slate-800 pb-2 last:border-0"
                  >
                    <div>
                      <div className="font-medium text-slate-200">{la.account_name}</div>
                      <div className="font-mono text-slate-500">{la.sub_account_id}</div>
                    </div>
                    <span className="text-slate-400">{la.status}</span>
                  </div>
                ))
              )}
            </div>
          </div>

          <div className="rounded-xl border border-slate-800 bg-slate-900 p-5">
            <h3 className="text-sm font-semibold text-white">Recent Ingestion & Reconciliation Runs</h3>
            <div className="mt-3 space-y-2 text-xs">
              {detailQuery.data.recent_ingestion_runs.length === 0 ? (
                <p className="text-slate-400">No ingestion runs completed yet.</p>
              ) : (
                detailQuery.data.recent_ingestion_runs.map((run) => (
                  <div
                    key={run.id}
                    className="flex items-center justify-between border-b border-slate-800 pb-2 last:border-0"
                  >
                    <div>
                      <div className="font-medium text-slate-200">
                        {run.run_kind} ({run.window_start} → {run.window_end})
                      </div>
                      <div className="text-slate-400">
                        Rows: {run.rows_processed} · Status: {run.status}
                      </div>
                    </div>
                    <span className="rounded border border-slate-700 px-2 py-0.5 font-mono text-slate-200">
                      {run.reconciliation_status}
                    </span>
                  </div>
                ))
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
