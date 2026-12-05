/**
 * Formats an exact Decimal string returned by the gnom backend API for display.
 * Avoids mutating or recomputing financial totals in JavaScript floating point.
 */
export function formatCurrencyDecimal(
  amountStr: string | null | undefined,
  currencyCode: string | null | undefined,
): string {
  if (!amountStr) return "—";
  const num = Number(amountStr);
  if (!Number.isFinite(num)) return amountStr;
  const currency = currencyCode && currencyCode.length === 3 ? currencyCode : "USD";
  return new Intl.NumberFormat("en-US", {
    style: "currency",
    currency,
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }).format(num);
}

export function formatPercentDecimal(pctStr: string | null | undefined): string {
  if (!pctStr) return "N/A";
  const num = Number(pctStr);
  if (!Number.isFinite(num)) return pctStr;
  const sign = num > 0 ? "+" : "";
  return `${sign}${num.toFixed(2)}%`;
}

export function isoDateOffset(daysOffset: number): string {
  const d = new Date();
  d.setUTCDate(d.getUTCDate() + daysOffset);
  return d.toISOString().slice(0, 10);
}

export function firstDayOfCurrentMonth(): string {
  const d = new Date();
  return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}-01`;
}

export function todayIsoDate(): string {
  return new Date().toISOString().slice(0, 10);
}
