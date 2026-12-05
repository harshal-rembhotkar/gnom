"use client";

import Link from "next/link";
import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import {
  Area,
  AreaChart,
  CartesianGrid,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";
import { ArrowRight, CheckCircle2, Clock, Cloud, AlertTriangle, TrendingUp } from "lucide-react";
import { apiClient, formatApiError, type Schemas } from "@/lib/api/client";
import {
  firstDayOfCurrentMonth,
  formatCurrencyDecimal,
  formatPercentDecimal,
  isoDateOffset,
  todayIsoDate,
} from "@/lib/format";

type CostBasis = "unblended" | "amortized";
type RangePreset = "mtd" | "7d" | "30d" | "90d";

function rangeForPreset(preset: RangePreset): { start: string; end: string } {
  const end = todayIsoDate();
  switch (preset) {
    case "mtd":
      return { start: firstDayOfCurrentMonth(), end };
    case "7d":
      return { start: isoDateOffset(-6), end };
    case "30d":
      return { start: isoDateOffset(-29), end };
    case "90d":
      return { start: isoDateOffset(-89), end };
  }
}

function ReconciliationBadge({ status }: { status: Schemas["ReconciliationStatus"] }) {
  const styles: Record<Schemas["ReconciliationStatus"], string> = {
    verified: "border-emerald-700/60 bg-emerald-950/60 text-emerald-300",
    mismatch: "border-rose-700/60 bg-rose-950/60 text-rose-300",
    incomplete: "border-amber-700/60 bg-amber-950/60 text-amber-300",
    pending: "border-slate-700 bg-slate-900 text-slate-300",
  };
  const Icon = status === "verified" ? CheckCircle2 : AlertTriangle;
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium ${styles[status]}`}
    >
      <Icon className="h-3.5 w-3.5" />
      Reconciliation: {status}
    </span>
  );
}

export default function OverviewPage() {
  const [preset, setPreset] = useState<RangePreset>("30d");
  const initialRange = rangeForPreset("30d");
  const [startDate, setStartDate] = useState(initialRange.start);
  const [endDate, setEndDate] = useState(initialRange.end);
  const [costBasis, setCostBasis] = useState<CostBasis>("unblended");
  const [accountFilter, setAccountFilter] = useState<string>("");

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

  const hasAccounts = (accountsQuery.data?.items.length ?? 0) > 0;

  const summaryQuery = useQuery({
    queryKey: ["cost-summary", startDate, endDate, costBasis, accountFilter],
    enabled: hasAccounts,
    queryFn: async () => {
      const { data, error } = await apiClient.GET("/api/v1/costs/summary", {
        params: {
          query: {
            start_date: startDate,
            end_date: endDate,
            cost_basis: costBasis,
            cloud_account_id: accountFilter || undefined,
          },
        },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
  });

  const timeseriesQuery = useQuery({
    queryKey: ["cost-timeseries", startDate, endDate, costBasis, accountFilter],
    enabled: hasAccounts,
    queryFn: async () => {
      const { data, error } = await apiClient.GET("/api/v1/costs/timeseries", {
        params: {
          query: {
            start_date: startDate,
            end_date: endDate,
            cost_basis: costBasis,
            cloud_account_id: accountFilter || undefined,
          },
        },
      });
      if (error || !data) throw new Error(formatApiError(error));
      return data;
    },
  });

  const applyPreset = (next: RangePreset) => {
    setPreset(next);
    const { start, end } = rangeForPreset(next);
    setStartDate(start);
    setEndDate(end);
  };

  if (accountsQuery.isLoading) {
    return (
      <div className="rounded-xl border border-slate-800 bg-slate-900 p-8 text-sm text-slate-400">
        Loading connected AWS accounts...
      </div>
    );
  }

  if (accountsQuery.isError) {
    return (
      <div className="rounded-xl border border-rose-800 bg-rose-950/40 p-6 text-sm text-rose-200">
        Failed to load accounts: {accountsQuery.error.message}
      </div>
    );
  }

  if (!hasAccounts) {
    return (
      <div className="mx-auto max-w-2xl rounded-xl border border-slate-800 bg-slate-900 p-10 text-center">
        <Cloud className="mx-auto h-10 w-10 text-emerald-400" />
        <h1 className="mt-4 text-2xl font-bold text-white">Connect Your First AWS Account</h1>
        <p className="mt-2 text-sm text-slate-400">
          gnom displays verified, reconciled AWS billing data — never placeholder or synthetic
          figures. Onboard a read-only Tier 0 IAM role with STS AssumeRole and ExternalId to start
          your 12-month Cost Explorer backfill.
        </p>
        <Link
          href="/accounts"
          className="mt-6 inline-flex items-center gap-2 rounded-lg bg-emerald-500 px-5 py-2.5 text-sm font-semibold text-slate-950 hover:bg-emerald-400"
        >
          Open AWS Onboarding Wizard
          <ArrowRight className="h-4 w-4" />
        </Link>
      </div>
    );
  }

  const summary = summaryQuery.data;
  const currency = summary?.currency_code ?? "USD";
  const chartData = (timeseriesQuery.data?.points ?? []).map((p) => ({
    date: p.date,
    amount: Number(p.amount),
    amountLabel: formatCurrencyDecimal(p.amount, currency),
  }));

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div>
          <h1 className="text-2xl font-bold text-white">Executive Spend Overview</h1>
          <div className="mt-1.5 flex flex-wrap items-center gap-3 text-xs text-slate-400">
            <span className="inline-flex items-center gap-1">
              <Clock className="h-3.5 w-3.5" />
              Data as of:{" "}
              {summary?.data_as_of
                ? new Date(summary.data_as_of).toLocaleString()
                : "Awaiting first sync"}
            </span>
            {summary && <ReconciliationBadge status={summary.reconciliation_status} />}
            {summary?.currency_code && (
              <span className="rounded border border-slate-700 bg-slate-900 px-2 py-0.5 text-slate-300">
                Currency: {summary.currency_code}
              </span>
            )}
          </div>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div className="inline-flex rounded-lg border border-slate-800 bg-slate-900 p-0.5">
            {(["mtd", "7d", "30d", "90d"] as const).map((p) => (
              <button
                key={p}
                type="button"
                onClick={() => applyPreset(p)}
                className={`rounded-md px-2.5 py-1 text-xs font-medium uppercase ${
                  preset === p
                    ? "bg-emerald-500 text-slate-950"
                    : "text-slate-300 hover:text-white"
                }`}
              >
                {p}
              </button>
            ))}
          </div>

          <input
            type="date"
            aria-label="Start date"
            value={startDate}
            onChange={(e) => setStartDate(e.target.value)}
            className="rounded-lg border border-slate-700 bg-slate-900 px-2.5 py-1 text-xs text-white"
          />
          <input
            type="date"
            aria-label="End date"
            value={endDate}
            onChange={(e) => setEndDate(e.target.value)}
            className="rounded-lg border border-slate-700 bg-slate-900 px-2.5 py-1 text-xs text-white"
          />

          <select
            aria-label="Cost basis"
            value={costBasis}
            onChange={(e) => setCostBasis(e.target.value as CostBasis)}
            className="rounded-lg border border-slate-700 bg-slate-900 px-2.5 py-1 text-xs text-white"
          >
            <option value="unblended">Unblended Cost</option>
            <option value="amortized">Amortized Cost</option>
          </select>

          <select
            aria-label="Cloud account filter"
            value={accountFilter}
            onChange={(e) => setAccountFilter(e.target.value)}
            className="rounded-lg border border-slate-700 bg-slate-900 px-2.5 py-1 text-xs text-white"
          >
            <option value="">All AWS Accounts</option>
            {(accountsQuery.data?.items ?? []).map((acct) => (
              <option key={acct.id} value={acct.id}>
                {acct.display_name} ({acct.external_account_id})
              </option>
            ))}
          </select>
        </div>
      </div>

      {summaryQuery.isError && (
        <div className="rounded-xl border border-rose-800 bg-rose-950/40 p-4 text-sm text-rose-200">
          {summaryQuery.error.message}
        </div>
      )}

      <div className="grid gap-4 md:grid-cols-3">
        <div className="rounded-xl border border-slate-800 bg-slate-900 p-5">
          <div className="text-xs font-medium uppercase tracking-wider text-slate-400">
            Total Spend ({costBasis})
          </div>
          <div className="mt-2 text-3xl font-bold text-white">
            {summaryQuery.isLoading
              ? "Loading..."
              : formatCurrencyDecimal(summary?.total_spend, currency)}
          </div>
          <div className="mt-1 text-xs text-slate-400">
            {startDate} to {endDate}
          </div>
        </div>

        <div className="rounded-xl border border-slate-800 bg-slate-900 p-5">
          <div className="text-xs font-medium uppercase tracking-wider text-slate-400">
            Prior Period Change
          </div>
          <div className="mt-2 flex items-baseline gap-2">
            <span className="text-3xl font-bold text-white">
              {summary ? formatPercentDecimal(summary.period_delta.pct_delta) : "—"}
            </span>
            <span className="text-xs text-slate-400">
              ({summary ? formatCurrencyDecimal(summary.period_delta.abs_delta, currency) : "—"})
            </span>
          </div>
          <div className="mt-1 text-xs text-slate-400">
            Prior period:{" "}
            {summary ? formatCurrencyDecimal(summary.period_delta.prior_total, currency) : "—"}
          </div>
        </div>

        <div className="rounded-xl border border-slate-800 bg-slate-900 p-5">
          <div className="flex items-center justify-between">
            <span className="text-xs font-medium uppercase tracking-wider text-slate-400">
              Linear EOM Forecast
            </span>
            <TrendingUp className="h-4 w-4 text-emerald-400" />
          </div>
          <div className="mt-2 text-3xl font-bold text-white">
            {summary?.mtd_forecast
              ? formatCurrencyDecimal(summary.mtd_forecast.forecasted_month_total, currency)
              : "Select MTD"}
          </div>
          <div className="mt-1 text-xs text-slate-400">
            {summary?.mtd_forecast
              ? `Daily run rate: ${formatCurrencyDecimal(summary.mtd_forecast.daily_run_rate, currency)} (${summary.mtd_forecast.elapsed_days}/${summary.mtd_forecast.days_in_month} days)`
              : "Switch range to MTD for linear month-end projection"}
          </div>
        </div>
      </div>

      <div className="rounded-xl border border-slate-800 bg-slate-900 p-6">
        <div className="mb-4 flex items-center justify-between">
          <h2 className="text-base font-semibold text-white">Daily Spend Trend</h2>
          <Link href="/explorer" className="text-xs font-medium text-emerald-400 hover:underline">
            Explore breakdowns & CSV export →
          </Link>
        </div>
        {chartData.length === 0 ? (
          <div className="flex h-64 items-center justify-center text-sm text-slate-400">
            {timeseriesQuery.isLoading
              ? "Loading daily time series..."
              : "No billing facts ingested yet for this date window."}
          </div>
        ) : (
          <div className="h-72 w-full">
            <ResponsiveContainer width="100%" height="100%">
              <AreaChart data={chartData}>
                <defs>
                  <linearGradient id="spendFill" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="5%" stopColor="#10b981" stopOpacity={0.35} />
                    <stop offset="95%" stopColor="#10b981" stopOpacity={0.0} />
                  </linearGradient>
                </defs>
                <CartesianGrid strokeDasharray="3 3" stroke="#1e293b" />
                <XAxis dataKey="date" stroke="#94a3b8" fontSize={12} />
                <YAxis stroke="#94a3b8" fontSize={12} />
                <Tooltip
                  contentStyle={{
                    backgroundColor: "#0f172a",
                    borderColor: "#334155",
                    borderRadius: "8px",
                    fontSize: "12px",
                  }}
                />
                <Area
                  type="monotone"
                  dataKey="amount"
                  stroke="#10b981"
                  strokeWidth={2}
                  fill="url(#spendFill)"
                />
              </AreaChart>
            </ResponsiveContainer>
          </div>
        )}
      </div>

      <div className="grid gap-6 md:grid-cols-2">
        <div className="rounded-xl border border-slate-800 bg-slate-900 p-6">
          <h2 className="mb-4 text-base font-semibold text-white">Top Services</h2>
          <div className="space-y-3">
            {(summary?.top_services ?? []).length === 0 ? (
              <p className="text-sm text-slate-400">No service data for selected window.</p>
            ) : (
              (summary?.top_services ?? []).map((item) => (
                <div
                  key={item.key}
                  className="flex items-center justify-between border-b border-slate-800/80 pb-2 text-sm last:border-0"
                >
                  <span className="truncate pr-4 text-slate-200">{item.key || "(Unassigned)"}</span>
                  <div className="text-right">
                    <div className="font-mono font-medium text-white">
                      {formatCurrencyDecimal(item.amount, currency)}
                    </div>
                    <div className="text-xs text-slate-400">
                      {item.share_pct != null ? `${item.share_pct}%` : "—"}
                    </div>
                  </div>
                </div>
              ))
            )}
          </div>
        </div>

        <div className="rounded-xl border border-slate-800 bg-slate-900 p-6">
          <h2 className="mb-4 text-base font-semibold text-white">Top Linked Accounts</h2>
          <div className="space-y-3">
            {(summary?.top_accounts ?? []).length === 0 ? (
              <p className="text-sm text-slate-400">No account data for selected window.</p>
            ) : (
              (summary?.top_accounts ?? []).map((item) => (
                <div
                  key={item.key}
                  className="flex items-center justify-between border-b border-slate-800/80 pb-2 text-sm last:border-0"
                >
                  <span className="font-mono text-slate-200">{item.key || "(Unassigned)"}</span>
                  <div className="text-right">
                    <div className="font-mono font-medium text-white">
                      {formatCurrencyDecimal(item.amount, currency)}
                    </div>
                    <div className="text-xs text-slate-400">
                      {item.share_pct != null ? `${item.share_pct}%` : "—"}
                    </div>
                  </div>
                </div>
              ))
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
