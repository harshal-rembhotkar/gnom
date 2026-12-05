const STORAGE_TOKEN_KEY = "gnom.oidc.access_token";
const STORAGE_TENANT_KEY = "gnom.active_tenant_id";
const STORAGE_VERIFIER_KEY = "gnom.oidc.pkce_verifier";
const STORAGE_STATE_KEY = "gnom.oidc.state";

export interface OidcRuntimeConfig {
  issuerUrl: string;
  clientId: string;
  redirectUri: string;
}

export function getOidcConfig(): OidcRuntimeConfig {
  const issuerUrl = (
    process.env.NEXT_PUBLIC_OIDC_ISSUER_URL ?? "http://localhost:8081/realms/gnom"
  ).replace(/\/+$/, "");
  const clientId = process.env.NEXT_PUBLIC_OIDC_CLIENT_ID ?? "gnom-web";
  const origin =
    typeof window !== "undefined" ? window.location.origin : "http://localhost:3000";
  return {
    issuerUrl,
    clientId,
    redirectUri: `${origin}/auth/callback`,
  };
}

function base64UrlEncode(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function randomBase64Url(byteLength: number): string {
  const bytes = new Uint8Array(byteLength);
  crypto.getRandomValues(bytes);
  return base64UrlEncode(bytes);
}

async function sha256Base64Url(input: string): Promise<string> {
  const data = new TextEncoder().encode(input);
  const hash = await crypto.subtle.digest("SHA-256", data);
  return base64UrlEncode(new Uint8Array(hash));
}

interface OidcDiscovery {
  authorization_endpoint: string;
  token_endpoint: string;
  end_session_endpoint?: string;
}

async function fetchDiscovery(issuerUrl: string): Promise<OidcDiscovery> {
  const resp = await fetch(`${issuerUrl}/.well-known/openid-configuration`);
  if (!resp.ok) {
    throw new Error(`OIDC discovery failed (${resp.status})`);
  }
  return (await resp.json()) as OidcDiscovery;
}

export async function beginOidcLogin(): Promise<void> {
  const cfg = getOidcConfig();
  const discovery = await fetchDiscovery(cfg.issuerUrl);
  const verifier = randomBase64Url(32);
  const challenge = await sha256Base64Url(verifier);
  const state = randomBase64Url(16);

  sessionStorage.setItem(STORAGE_VERIFIER_KEY, verifier);
  sessionStorage.setItem(STORAGE_STATE_KEY, state);

  const params = new URLSearchParams({
    client_id: cfg.clientId,
    redirect_uri: cfg.redirectUri,
    response_type: "code",
    scope: "openid profile email",
    code_challenge: challenge,
    code_challenge_method: "S256",
    state,
  });

  window.location.assign(`${discovery.authorization_endpoint}?${params.toString()}`);
}

export async function completeOidcCallback(code: string, state: string): Promise<string> {
  const expectedState = sessionStorage.getItem(STORAGE_STATE_KEY);
  const verifier = sessionStorage.getItem(STORAGE_VERIFIER_KEY);
  if (!expectedState || !verifier || state !== expectedState) {
    throw new Error("Invalid OIDC login state or missing PKCE verifier");
  }

  const cfg = getOidcConfig();
  const discovery = await fetchDiscovery(cfg.issuerUrl);

  const body = new URLSearchParams({
    grant_type: "authorization_code",
    client_id: cfg.clientId,
    redirect_uri: cfg.redirectUri,
    code,
    code_verifier: verifier,
  });

  const resp = await fetch(discovery.token_endpoint, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: body.toString(),
  });
  if (!resp.ok) {
    const detail = await resp.text();
    throw new Error(`OIDC token exchange failed (${resp.status}): ${detail}`);
  }

  const payload = (await resp.json()) as { access_token?: string };
  if (!payload.access_token) {
    throw new Error("OIDC token response did not include access_token");
  }

  sessionStorage.removeItem(STORAGE_VERIFIER_KEY);
  sessionStorage.removeItem(STORAGE_STATE_KEY);
  sessionStorage.setItem(STORAGE_TOKEN_KEY, payload.access_token);
  return payload.access_token;
}

export function getAccessToken(): string | null {
  if (typeof window === "undefined") return null;
  return sessionStorage.getItem(STORAGE_TOKEN_KEY);
}

export function clearSession(): void {
  if (typeof window === "undefined") return;
  sessionStorage.removeItem(STORAGE_TOKEN_KEY);
  localStorage.removeItem(STORAGE_TENANT_KEY);
}

export function getActiveTenantId(): string | null {
  if (typeof window === "undefined") return null;
  return localStorage.getItem(STORAGE_TENANT_KEY);
}

export function setActiveTenantId(tenantId: string): void {
  if (typeof window === "undefined") return;
  localStorage.setItem(STORAGE_TENANT_KEY, tenantId);
}
