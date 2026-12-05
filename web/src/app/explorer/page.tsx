"use client";

import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Download, Info } from "lucide-react";
import { apiClient, downloadCostsCsv, formatApiError } from "@/lib/api/client";
import { formatCurrencyDecimal, isoDateOffset, todayIsoDate } from "@/lib/format";

type GroupBy = "service" | "account" | "region" | "charge_category";
type CostBasis = "unblended" | "amortized";

export default function ExplorerPage() {
  const [groupBy, setGroupBy] = useState<GroupBy>("service");
  const [costBasis, setCostBasis] = useState<CostBasis>("unblended");
  const [startDate, setStartDate] = useState(isoDateOffset(-29));
  const [endDate, setEndDate] = useState(todayIsoDate());
  const [subAccountId, setSubAccountId] = useState("");
  const [serviceName, setServiceName] = useState("");
  const [regionId, setRegionId] = useState("");
  const [cursor, setCursor] = useState<number | undefined>(undefined);
  const [csvError, setCsvError] = useState<string | null>(null);

  const breakdownQuery = useQuery({
    queryKey: [
      "cost-breakdown",
      groupBy,
      costBasis,
      startDate,
      endDate,
      subAccountId,
      serviceName,
      regionId,
      cursor,
    ],
    queryFn: async () => {
      const { data, error } = await apiClient.GET("/api/v1/costs/breakdown", {
        params: {
          query: {
            group_by: groupBy,
            cost_basis: costBasis,
            start_date: startDate,
            end_date: endDate,
            sub_account_id: subAccountId.trim() || undefined,
            service_name: serviceName.trim() || undefined,
            region_id: regionId.trim() || undefined,
            cursor,
            limit: 50,
          },
        },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
  });

  const data = breakdownQuery.data;
  const currency = data?.currency_code ?? "USD";

  const handleExportCsv = async () => {
    setCsvError(null);
    try {
      await downloadCostsCsv({
        group_by: groupBy,
        cost_basis: costBasis,
        start_date: startDate,
        end_date: endDate,
        sub_account_id: subAccountId.trim() || undefined,
        service_name: serviceName.trim() || undefined,
        region_id: regionId.trim() || undefined,
      });
    } catch (err) {
      setCsvError(formatApiError(err));
    }
  };

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div>
          <h1 className="text-2xl font-bold text-white">Cost Breakdown Explorer</h1>
          <p className="mt-1 text-sm text-slate-400">
            Deterministic Decimal aggregation over reconciled AWS Cost Explorer slices.
          </p>
        </div>

        <button
          type="button"
          onClick={() => void handleExportCsv()}
          className="inline-flex items-center gap-2 rounded-lg border border-slate-700 bg-slate-800 px-4 py-2 text-xs font-semibold text-white hover:bg-slate-700"
        >
          <Download className="h-4 w-4 text-emerald-400" />
          Export CSV
        </button>
      </div>

      <div className="flex items-start gap-2.5 rounded-xl border border-slate-800 bg-slate-900/70 p-4 text-xs text-slate-300">
        <Info className="mt-0.5 h-4 w-4 shrink-0 text-emerald-400" />
        <p>
          <strong>Milestone 1 Cost Explorer Scope:</strong> Supports exact 2-dimensional slice
          queries (Account × Service, Service × Region, Charge Category, and Org Total). Combining
          Account + Region simultaneously returns HTTP 422 rather than approximate numbers; full
          multi-dimensional and resource-level filtering unlocks with Milestone 2 FOCUS 1.2 / CUR
          2.0 ingestion.
        </p>
      </div>

      <div className="grid gap-3 rounded-xl border border-slate-800 bg-slate-900 p-4 sm:grid-cols-2 lg:grid-cols-6">
        <div>
          <label className="block text-xs text-slate-400">Group By</label>
          <select
            value={groupBy}
            onChange={(e) => {
              setGroupBy(e.target.value as GroupBy);
              setCursor(undefined);
            }}
            className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-2.5 py-1.5 text-xs text-white"
          >
            <option value="service">Service</option>
            <option value="account">Linked Account</option>
            <option value="region">Region</option>
            <option value="charge_category">Charge Category</option>
          </select>
        </div>

        <div>
          <label className="block text-xs text-slate-400">Cost Basis</label>
          <select
            value={costBasis}
            onChange={(e) => {
              setCostBasis(e.target.value as CostBasis);
              setCursor(undefined);
            }}
            className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-2.5 py-1.5 text-xs text-white"
          >
            <option value="unblended">Unblended</option>
            <option value="amortized">Amortized</option>
          </select>
        </div>

        <div>
          <label className="block text-xs text-slate-400">Start Date</label>
          <input
            type="date"
            value={startDate}
            onChange={(e) => {
              setStartDate(e.target.value);
              setCursor(undefined);
            }}
            className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-2.5 py-1.5 text-xs text-white"
          />
        </div>

        <div>
          <label className="block text-xs text-slate-400">End Date</label>
          <input
            type="date"
            value={endDate}
            onChange={(e) => {
              setEndDate(e.target.value);
              setCursor(undefined);
            }}
            className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-2.5 py-1.5 text-xs text-white"
          />
        </div>

        <div>
          <label className="block text-xs text-slate-400">Filter Account ID</label>
          <input
            value={subAccountId}
            onChange={(e) => {
              setSubAccountId(e.target.value);
              setCursor(undefined);
            }}
            placeholder="e.g. 123456789012"
            className="mt-1 w-full rounded-lg border border-slate-700 bg-slate-950 px-2.5 py-1.5 text-xs text-white"
          />
        </div>

        <div>
          <label className="block text-xs text-slate-400">Filter Region / Service</label>
          <div className="mt-1 flex gap-1">
            <input
              value={serviceName}
              onChange={(e) => {
                setServiceName(e.target.value);
                setCursor(undefined);
              }}
              placeholder="Service"
              className="w-1/2 rounded-lg border border-slate-700 bg-slate-950 px-2 py-1.5 text-xs text-white"
            />
            <input
              value={regionId}
              onChange={(e) => {
                setRegionId(e.target.value);
                setCursor(undefined);
              }}
              placeholder="Region"
              className="w-1/2 rounded-lg border border-slate-700 bg-slate-950 px-2 py-1.5 text-xs text-white"
            />
          </div>
        </div>
      </div>

      {csvError && (
        <div className="rounded-xl border border-rose-800 bg-rose-950/40 p-4 text-xs text-rose-200">
          {csvError}
        </div>
      )}

      {breakdownQuery.isError ? (
        <div className="rounded-xl border border-amber-700/70 bg-amber-950/40 p-5 text-sm text-amber-200">
          {breakdownQuery.error.message}
        </div>
      ) : (
        <div className="overflow-hidden rounded-xl border border-slate-800 bg-slate-900">
          <div className="flex items-center justify-between border-b border-slate-800 px-6 py-4">
            <div className="text-sm font-medium text-slate-200">
              Total:{" "}
              <span className="font-mono font-bold text-white">
                {data ? formatCurrencyDecimal(data.total_spend, currency) : "—"}
              </span>
            </div>
            <div className="text-xs text-slate-400">
              Slice: <span className="font-mono text-slate-300">{data?.slice_type ?? "—"}</span>
            </div>
          </div>

          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-800 bg-slate-950/60 text-xs uppercase text-slate-400">
              <tr>
                <th className="px-6 py-3">{groupBy.replace("_", " ")}</th>
                <th className="px-6 py-3 text-right">Amount ({currency})</th>
                <th className="px-6 py-3 text-right">Share</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-800/80">
              {breakdownQuery.isLoading ? (
                <tr>
                  <td colSpan={3} className="px-6 py-8 text-center text-slate-400">
                    Loading breakdown...
                  </td>
                </tr>
              ) : (data?.items.length ?? 0) === 0 ? (
                <tr>
                  <td colSpan={3} className="px-6 py-8 text-center text-slate-400">
                    No billing rows found for the selected filters.
                  </td>
                </tr>
              ) : (
                (data?.items ?? []).map((row) => (
                  <tr key={row.key} className="hover:bg-slate-800/40">
                    <td className="px-6 py-3 font-medium text-slate-200">
                      {row.key || "(Unassigned)"}
                    </td>
                    <td className="px-6 py-3 text-right font-mono text-white">
                      {formatCurrencyDecimal(row.amount, currency)}
                    </td>
                    <td className="px-6 py-3 text-right font-mono text-slate-400">
                      {row.share_pct != null ? `${row.share_pct}%` : "—"}
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>

          <div className="flex items-center justify-between border-t border-slate-800 px-6 py-3 text-xs">
            <button
              type="button"
              disabled={cursor === undefined}
              onClick={() => setCursor(undefined)}
              className="rounded border border-slate-700 px-3 py-1 text-slate-300 hover:bg-slate-800 disabled:opacity-40"
            >
              First Page
            </button>
            <button
              type="button"
              disabled={data?.next_cursor == null}
              onClick={() => {
                if (data?.next_cursor != null) setCursor(data.next_cursor);
              }}
              className="rounded border border-slate-700 px-3 py-1 text-slate-300 hover:bg-slate-800 disabled:opacity-40"
            >
              Next Page →
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
