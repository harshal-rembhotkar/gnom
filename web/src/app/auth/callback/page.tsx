"use client";

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import { completeOidcCallback } from "@/lib/auth/oidc";

export default function OidcCallbackPage() {
  const router = useRouter();
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const code = params.get("code");
    const state = params.get("state");
    const errParam = params.get("error_description") ?? params.get("error");

    if (errParam) {
      setError(errParam);
      return;
    }
    if (!code || !state) {
      setError("Missing OIDC authorization code or state parameter.");
      return;
    }

    completeOidcCallback(code, state)
      .then(() => {
        router.replace("/");
      })
      .catch((err: unknown) => {
        setError(err instanceof Error ? err.message : "OIDC callback failed");
      });
  }, [router]);

  return (
    <div className="flex min-h-screen items-center justify-center bg-slate-950 px-6">
      <div className="w-full max-w-md rounded-xl border border-slate-800 bg-slate-900 p-8 text-center">
        {error ? (
          <>
            <h1 className="text-lg font-semibold text-rose-400">Sign-in Failed</h1>
            <p className="mt-2 text-sm text-slate-300">{error}</p>
            <button
              type="button"
              onClick={() => router.replace("/")}
              className="mt-6 rounded-lg bg-slate-800 px-4 py-2 text-sm font-medium text-white hover:bg-slate-700"
            >
              Return to Sign In
            </button>
          </>
        ) : (
          <p className="text-sm text-slate-300">Completing OIDC authentication...</p>
        )}
      </div>
    </div>
  );
}
