"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { RotateCcw, ShieldAlert } from "lucide-react";
import { apiClient, formatApiError } from "@/lib/api/client";

export default function OperationsPage() {
  const queryClient = useQueryClient();

  const dlqQuery = useQuery({
    queryKey: ["dead-letter-jobs"],
    queryFn: async () => {
      const { data, error } = await apiClient.GET("/api/v1/jobs/dead-letter", {
        params: { query: { limit: 50 } },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
  });

  const replayMutation = useMutation({
    mutationFn: async (jobId: string) => {
      const { data, error } = await apiClient.POST("/api/v1/jobs/{id}/replay", {
        params: { path: { id: jobId } },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["dead-letter-jobs"] });
    },
  });

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-bold text-white">Operations & Dead-Letter Queue</h1>
        <p className="mt-1 text-sm text-slate-400">
          Inspect failed background jobs scoped strictly to your organization and replay them after
          remediation. Requires <code className="text-slate-200">finops_admin</code> or{" "}
          <code className="text-slate-200">org_admin</code> role.
        </p>
      </div>

      {replayMutation.isError && (
        <div className="rounded-xl border border-rose-800 bg-rose-950/40 p-4 text-sm text-rose-200">
          Replay failed: {replayMutation.error.message}
        </div>
      )}

      {dlqQuery.isError ? (
        <div className="flex items-start gap-3 rounded-xl border border-amber-700/70 bg-amber-950/40 p-5 text-sm text-amber-200">
          <ShieldAlert className="mt-0.5 h-5 w-5 shrink-0" />
          <div>
            <div className="font-semibold">Access Restricted or Request Failed</div>
            <p className="mt-1 text-xs">{dlqQuery.error.message}</p>
          </div>
        </div>
      ) : (
        <div className="overflow-hidden rounded-xl border border-slate-800 bg-slate-900">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-800 bg-slate-950/60 text-xs uppercase text-slate-400">
              <tr>
                <th className="px-6 py-3">Job Type</th>
                <th className="px-6 py-3">Attempts</th>
                <th className="px-6 py-3">Last Error</th>
                <th className="px-6 py-3">Created</th>
                <th className="px-6 py-3 text-right">Action</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-800/80">
              {dlqQuery.isLoading ? (
                <tr>
                  <td colSpan={5} className="px-6 py-8 text-center text-slate-400">
                    Loading dead-letter queue...
                  </td>
                </tr>
              ) : (dlqQuery.data?.items.length ?? 0) === 0 ? (
                <tr>
                  <td colSpan={5} className="px-6 py-8 text-center text-slate-400">
                    Dead-letter queue is empty. All background jobs are healthy.
                  </td>
                </tr>
              ) : (
                (dlqQuery.data?.items ?? []).map((job) => (
                  <tr key={job.id} className="hover:bg-slate-800/40">
                    <td className="px-6 py-4">
                      <div className="font-mono text-xs font-semibold text-white">
                        {job.job_type}
                      </div>
                      <div className="font-mono text-[11px] text-slate-500">{job.id}</div>
                    </td>
                    <td className="px-6 py-4 font-mono text-xs text-slate-300">
                      {job.attempts} / {job.max_attempts}
                    </td>
                    <td className="max-w-md truncate px-6 py-4 text-xs text-rose-300">
                      {job.last_error ?? "—"}
                    </td>
                    <td className="px-6 py-4 text-xs text-slate-400">
                      {new Date(job.created_at).toLocaleString()}
                    </td>
                    <td className="px-6 py-4 text-right">
                      <button
                        type="button"
                        disabled={replayMutation.isPending}
                        onClick={() => replayMutation.mutate(job.id)}
                        className="inline-flex items-center gap-1.5 rounded-md bg-emerald-500 px-3 py-1.5 text-xs font-semibold text-slate-950 hover:bg-emerald-400 disabled:opacity-50"
                      >
                        <RotateCcw className="h-3.5 w-3.5" />
                        Replay
                      </button>
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
