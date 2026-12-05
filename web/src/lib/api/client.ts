import createClient, { type Middleware } from "openapi-fetch";
import type { paths, components } from "./schema";
import { getAccessToken, getActiveTenantId } from "@/lib/auth/oidc";

export type Schemas = components["schemas"];
export type ProblemDetails = Schemas["ProblemDetails"];

export function getApiBaseUrl(): string {
  return (process.env.NEXT_PUBLIC_API_BASE_URL ?? "http://localhost:8080").replace(/\/+$/, "");
}

const authAndTenantMiddleware: Middleware = {
  async onRequest({ request }) {
    const token = getAccessToken();
    if (token) {
      request.headers.set("Authorization", `Bearer ${token}`);
    }
    const tenantId = getActiveTenantId();
    if (tenantId) {
      request.headers.set("X-Tenant-Id", tenantId);
    }
    return request;
  },
};

export const apiClient = createClient<paths>({
  baseUrl: getApiBaseUrl(),
});

apiClient.use(authAndTenantMiddleware);

export function formatApiError(err: unknown): string {
  if (err && typeof err === "object" && "detail" in err && typeof err.detail === "string") {
    return err.detail;
  }
  if (err instanceof Error) {
    return err.message;
  }
  return "Request failed";
}

export async function downloadCostsCsv(params: Record<string, string | undefined>): Promise<void> {
  const qs = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v) qs.set(k, v);
  }
  const headers: Record<string, string> = {};
  const token = getAccessToken();
  if (token) headers.Authorization = `Bearer ${token}`;
  const tenantId = getActiveTenantId();
  if (tenantId) headers["X-Tenant-Id"] = tenantId;

  const resp = await fetch(`${getApiBaseUrl()}/api/v1/costs/export.csv?${qs.toString()}`, {
    headers,
  });
  if (!resp.ok) {
    throw new Error(`CSV export failed (${resp.status})`);
  }
  const blob = await resp.blob();
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `gnom-costs-${params.start_date ?? "export"}.csv`;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}
