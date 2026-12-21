import { ref } from "vue";
import { defineStore } from "pinia";
import * as authService from "../services/auth";
import { filterVisibleProviders } from "../config/providerVisibility";
import { normalizeAppError } from "../services/errors";
import type { AppErrorPayload } from "../types";
import { getClaudeConnection } from "../services/claudeConnection";

export interface AuthStatusLoadFailure {
  target: "providers" | "codex";
  error: AppErrorPayload;
}

export const useAuthStore = defineStore("auth", () => {
  const isAuthenticated = ref(false);
  const hasApiKey = ref(false);
  const claudeCodeAvailable = ref(false);
  const codexAuthenticated = ref(false);
  const codexValidationFailed = ref(false);
  const authChecked = ref(false);

  /** Lightweight auth check — only getAuthStatus, no provider details. */
  async function checkAuthLight(markChecked = true) {
    try {
      const status = await authService.getAuthStatus();
      isAuthenticated.value = status.authenticated;
      hasApiKey.value = status.hasApiKey;
    } catch (e) {
      console.error("get_auth_status failed:", e);
      isAuthenticated.value = false;
    }
    if (markChecked) {
      authChecked.value = true;
    }
  }

  /** Full auth check including provider details and codex status.
   *  `authChecked` is a one-shot latch ("first check completed") — re-checks
   *  must NOT reset it to false: the whole app layout is gated on it in
   *  App.vue, so a mid-session reset unmounts and rebuilds every tab. */
  async function checkAuth(): Promise<AuthStatusLoadFailure[]> {
    try {
      await checkAuthLight(false);
      return await loadProviderStatus();
    } finally {
      authChecked.value = true;
    }
  }

  function applyCodexStatus(status: authService.CodexStatus) {
    codexAuthenticated.value = status.authenticated;
    codexValidationFailed.value = Boolean(status.validationFailed);
  }

  async function loadProviderStatus(): Promise<AuthStatusLoadFailure[]> {
    const failures: AuthStatusLoadFailure[] = [];
    // Connection metadata is local configuration; updating selector labels
    // must not start SSH, unlock a keychain or contact a model endpoint.
    const connection = getClaudeConnection().catch((error) => {
      console.warn("get_claude_connection failed:", error);
    });
    try {
      const providers = filterVisibleProviders(await authService.getProviders());
      const or = providers.find((p) => p.id === "openrouter");
      hasApiKey.value = !!or?.hasKey;
      const an = providers.find((p) => p.id === "anthropic");
      isAuthenticated.value = !!an?.hasKey;
      const cli = providers.find((p) => p.id === "claude_code");
      // Installed but explicitly logged out counts as unavailable; an unknown
      // login state (loggedIn absent) stays available and fails lazily at run
      // time with a login hint.
      claudeCodeAvailable.value = !!cli?.hasKey && cli?.loggedIn !== false;
    } catch (e) {
      console.error("get_providers failed:", e);
      failures.push({
        target: "providers",
        error: normalizeAppError(e),
      });
    }
    try {
      applyCodexStatus(await authService.codexStatus());
    } catch (e) {
      console.error("[Auth] codexStatus failed:", e);
      failures.push({
        target: "codex",
        error: normalizeAppError(e),
      });
    }
    await connection;
    return failures;
  }

  return {
    isAuthenticated,
    hasApiKey,
    claudeCodeAvailable,
    codexAuthenticated,
    codexValidationFailed,
    applyCodexStatus,
    authChecked,
    checkAuthLight,
    checkAuth,
    loadProviderStatus,
  };
});
