import { resetWorkspaceEventHubForTests } from "../services/workspaceEventHub";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { nextTick, reactive } from "vue";
import { listen } from "@tauri-apps/api/event";
import { invalidateSkills } from "../composables/useSkills";

let uiStoreMock: any;
let authStoreMock: any;
let agentStoreMock: any;
let modelStoreMock: any;
let projectStoreMock: any;
let workspaceContextStoreMock: any;
let chatStoreMock: any;
let notificationStoreMock: any;
let loadSkillsMock: ReturnType<typeof vi.fn>;
let maybeNotifyStreamEventMock: any;
let resetSystemNotificationStateMock: any;
let displaySettingsMock: any;

vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: vi.fn() }));
vi.mock("../services/asyncTasks", () => ({ cancelBackgroundTask: vi.fn() }));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(),
  emit: vi.fn(),
}));

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    constructor(..._args: any[]) {}
    once(..._args: any[]) {}
  },
}));

vi.mock("../stores/ui", () => ({
  useUiStore: () => uiStoreMock,
}));

vi.mock("../stores/auth", () => ({
  useAuthStore: () => authStoreMock,
}));

vi.mock("../stores/agent", () => ({
  useAgentStore: () => agentStoreMock,
}));

vi.mock("../stores/model", () => ({
  useModelStore: () => modelStoreMock,
}));

const newSessionSelectionMock = vi.hoisted(() => ({
  applyNewSessionSelection: vi.fn(),
  rememberChatSelection: vi.fn(),
}));
vi.mock("../composables/newSessionSelection", () => newSessionSelectionMock);

vi.mock("../stores/project", () => ({
  useProjectStore: () => projectStoreMock,
}));

vi.mock("../stores/workspaceContext", () => ({
  useWorkspaceContextStore: () => workspaceContextStoreMock,
}));

vi.mock("../stores/chat", () => ({
  useChatStore: () => chatStoreMock,
}));

vi.mock("../stores/notification", () => ({
  useNotificationStore: () => notificationStoreMock,
}));

vi.mock("../composables/useDisplaySettings", () => ({
  useDisplaySettings: () => ({ state: displaySettingsMock }),
}));

vi.mock("../composables/useSkills", () => ({
  invalidateSkills: vi.fn(),
  useSkills: () => ({
    skillItems: [],
    loadSkills: loadSkillsMock,
  }),
}));

vi.mock("../services/errors", () => ({
  normalizeAppError: (error: unknown) => error,
}));

vi.mock("../services/systemNotifications", () => ({
  maybeNotifyStreamEvent: (...args: unknown[]) => maybeNotifyStreamEventMock(...args),
  resetSystemNotificationState: (...args: unknown[]) => resetSystemNotificationStateMock(...args),
}));

vi.mock("../services/tauriRuntime", () => ({
  hasTauriWindowRuntime: () => true,
  getCurrentTauriWindowLabel: () => "main",
  showCurrentTauriWindow: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("../composables/warmupCache", () => ({
  setScope: vi.fn(),
  setWarmup: vi.fn(),
  clearWarmup: vi.fn(),
}));

vi.mock("../services/auth", () => ({
  getProviders: vi.fn(),
  codexStatus: vi.fn(),
}));

vi.mock("../services/model", () => ({
  getModelDefaults: vi.fn(),
  getCustomProviders: vi.fn(),
}));

vi.mock("../services/permissions", () => ({
  getToolPermissions: vi.fn(),
}));

vi.mock("../services/git", () => ({
  gitProbe: vi.fn(),
  gitHistorySnapshot: vi.fn(),
  gitStatus: vi.fn(),
  gitBranches: vi.fn(),
  gitSubmodules: vi.fn(),
}));

vi.mock("../services/knowledge", () => ({
  knowledgeList: vi.fn(),
  knowledgeListPage: vi.fn().mockResolvedValue({
    items: [],
    nextCursor: null,
  }),
  knowledgeGetLexicalRebuildStatus: vi.fn().mockResolvedValue({
    running: false,
    stage: null,
    detail: null,
    currentFile: null,
    processedDocs: null,
    totalDocs: null,
    error: null,
    startedAt: null,
    completedAt: null,
  }),
}));

vi.mock("../services/knowledgeLexicalProgressWindow", () => ({
  getKnowledgeLexicalProgressRunKey: vi.fn().mockReturnValue(""),
  isKnowledgeLexicalProgressWindowLocation: () => false,
  KNOWLEDGE_LEXICAL_REBUILD_STATUS_EVENT: "knowledge-lexical-rebuild-status",
  openKnowledgeLexicalProgressWindow: vi.fn().mockResolvedValue(undefined),
  shouldAutoOpenKnowledgeLexicalProgressWindow: vi.fn().mockReturnValue(false),
}));

vi.mock("../services/agent", () => ({
  listAgents: vi.fn(),
  listSubagentDefs: vi.fn(),
}));

vi.mock("../config/providerVisibility", () => ({
  filterVisibleProviders: (providers: unknown) => providers,
}));

vi.mock("../i18n", () => ({
  t: (key: string, ...args: (string | number)[]) =>
    args.length > 0 ? `${key}: ${args.join(" ")}` : key,
}));

async function loadUseAppBootstrap() {
  const mod = await import("../composables/useAppBootstrap");
  return mod.useAppBootstrap;
}

describe("useAppBootstrap onboarding completion", () => {
  beforeEach(() => {
    resetWorkspaceEventHubForTests();
    vi.mocked(listen).mockReset().mockResolvedValue(vi.fn());
    vi.mocked(invalidateSkills).mockClear();
    loadSkillsMock = vi.fn().mockResolvedValue(undefined);
    maybeNotifyStreamEventMock = vi.fn().mockResolvedValue(undefined);
    resetSystemNotificationStateMock = vi.fn();
    displaySettingsMock = reactive({
      cacheInvalidationWarningsEnabled: false,
    });

    uiStoreMock = reactive({
      activeTab: "chat",
      completeOnboarding: vi.fn(),
      init: vi.fn().mockResolvedValue(undefined),
      setTab: vi.fn(),
      cleanup: vi.fn(),
    });

    authStoreMock = reactive({
      checkAuth: vi.fn().mockResolvedValue([]),
      checkAuthLight: vi.fn().mockResolvedValue([]),
    });

    agentStoreMock = reactive({
      selectedAgentId: "",
      agents: [],
      loadAppAgents: vi.fn().mockResolvedValue(undefined),
      loadAgents: vi.fn().mockResolvedValue(undefined),
      loadWorkspaceAgents: vi.fn().mockResolvedValue(undefined),
    });

    modelStoreMock = reactive({
      effort: "none",
      defaultEffort: "none",
      codexFastMode: false,
      defaultCodexFastMode: false,
      hasUserDefaultEffort: false,
      loadDebugMode: vi.fn().mockResolvedValue(undefined),
      loadModelDefaults: vi.fn().mockResolvedValue(undefined),
      loadLastModel: vi.fn().mockResolvedValue(undefined),
      loadAgentModelPreferences: vi.fn().mockResolvedValue(undefined),
      loadLastEffort: vi.fn().mockResolvedValue(undefined),
      loadCodexFastMode: vi.fn().mockResolvedValue(undefined),
      loadCustomProviders: vi.fn().mockResolvedValue(undefined),
      loadCodexModelConfig: vi.fn().mockResolvedValue(undefined),
      loadCodexAvailableModels: vi.fn().mockResolvedValue(undefined),
      resolveSelectedModel: vi.fn(),
      activateAgentPreference: vi.fn((_agentId: string, fallbackEffort: string, applySelection: boolean) => {
        if (applySelection) modelStoreMock.effort = fallbackEffort;
      }),
      applyContextEffort: vi.fn((level: string | null | undefined) => {
        modelStoreMock.effort = level || "none";
      }),
      restoreDefaultEffort: vi.fn(() => {
        modelStoreMock.effort = modelStoreMock.defaultEffort;
      }),
      applyContextCodexFastMode: vi.fn((enabled: boolean | null | undefined) => {
        modelStoreMock.codexFastMode = enabled ?? modelStoreMock.defaultCodexFastMode;
      }),
      restoreDefaultCodexFastMode: vi.fn(() => {
        modelStoreMock.codexFastMode = modelStoreMock.defaultCodexFastMode;
      }),
    });

    projectStoreMock = reactive({
      workingDir: "",
      loadWorkingDir: vi.fn().mockResolvedValue(undefined),
      loadRecentDirs: vi.fn().mockResolvedValue(undefined),
      checkUnityConnection: vi.fn().mockResolvedValue(undefined),
      checkUnityPlugin: vi.fn().mockResolvedValue(undefined),
      loadAssetDbStatus: vi.fn().mockResolvedValue(undefined),
      handleUnityConnectionStatus: vi.fn(),
      handleUnityConnectionStatusDetail: vi.fn(),
    });
    workspaceContextStoreMock = reactive({
      focusedWorkspaceRef: {
        checkoutId: "checkout-test",
        expectedGeneration: 7,
      },
      applyWorkspaceEvent: vi.fn().mockReturnValue(true),
    });

    chatStoreMock = reactive({
      activeSessionId: null,
      sessionEffort: null,
      sessionFastMode: null,
      sessions: [],
      refreshSessions: vi.fn().mockResolvedValue(undefined),
      loadToolPermissionMode: vi.fn().mockResolvedValue(undefined),
      handleStreamEvent: vi.fn().mockReturnValue(true),
      syncActiveSessionSelection: vi.fn().mockResolvedValue(undefined),
      applyActiveSessionExecutionState: vi.fn(),
      refreshSessionAfterExternalChange: vi.fn().mockResolvedValue(undefined),
      applySessionTitleUpdate: vi.fn(),
      cleanupAnim: vi.fn(),
    });

    notificationStoreMock = {
      addNotice: vi.fn(),
      clearByOperation: vi.fn(),
    };
  });

  it("uses the agent default effort when no user default exists", async () => {
    chatStoreMock.activeSessionId = "session-1";
    agentStoreMock.selectedAgentId = "qa";
    agentStoreMock.agents = [
      { id: "unity", defaultEffort: "medium" },
      { id: "qa", defaultEffort: "low" },
    ];

    const useAppBootstrap = await loadUseAppBootstrap();
    useAppBootstrap();
    await nextTick();

    expect(modelStoreMock.applyContextEffort).toHaveBeenLastCalledWith("low");

    modelStoreMock.applyContextEffort.mockClear();
    modelStoreMock.restoreDefaultEffort.mockClear();

    chatStoreMock.activeSessionId = null;
    agentStoreMock.selectedAgentId = "unity";
    await nextTick();

    // A new session tracks the Agent and takes the workspace's remembered selection.
    expect(modelStoreMock.activateAgentPreference).toHaveBeenLastCalledWith("unity", "medium", false);
    expect(newSessionSelectionMock.applyNewSessionSelection).toHaveBeenLastCalledWith({ agentId: "unity" });
    expect(modelStoreMock.restoreDefaultEffort).not.toHaveBeenCalled();
    expect(modelStoreMock.applyContextEffort).not.toHaveBeenCalled();
  });

  it("keeps the saved user default effort while a session is active", async () => {
    modelStoreMock.defaultEffort = "high";
    modelStoreMock.hasUserDefaultEffort = true;
    chatStoreMock.activeSessionId = "session-1";
    agentStoreMock.selectedAgentId = "unity";
    agentStoreMock.agents = [
      { id: "unity", defaultEffort: "medium" },
    ];

    const useAppBootstrap = await loadUseAppBootstrap();
    useAppBootstrap();
    await nextTick();

    expect(modelStoreMock.restoreDefaultEffort).toHaveBeenCalledTimes(1);
    expect(modelStoreMock.applyContextEffort).not.toHaveBeenCalled();
    expect(modelStoreMock.effort).toBe("high");
  });

  it("keeps the active session model when refreshing settings defaults", async () => {
    chatStoreMock.activeSessionId = "session-1";
    const useAppBootstrap = await loadUseAppBootstrap();
    const bootstrap = useAppBootstrap();

    await bootstrap.refreshAfterSettings();

    expect(modelStoreMock.resolveSelectedModel).toHaveBeenLastCalledWith(false);

    chatStoreMock.activeSessionId = null;
    await bootstrap.refreshAfterSettings();

    expect(modelStoreMock.resolveSelectedModel).toHaveBeenLastCalledWith(true);
  });

  it("reloads sessions after onboarding completes", async () => {
    const useAppBootstrap = await loadUseAppBootstrap();
    const { onOnboardingCompleted } = useAppBootstrap();

    await onOnboardingCompleted();

    expect(uiStoreMock.completeOnboarding).toHaveBeenCalledTimes(1);
    expect(modelStoreMock.loadLastEffort).toHaveBeenCalledTimes(1);
    expect(chatStoreMock.refreshSessions).toHaveBeenCalledTimes(1);
    expect(agentStoreMock.loadAppAgents).toHaveBeenCalledTimes(1);
    expect(agentStoreMock.loadWorkspaceAgents).toHaveBeenCalledTimes(1);
  });

  it("runs auth alongside workspace recovery, then subscribes before loading scoped state", async () => {
    let restore!: () => void;
    const workspaceReady = new Promise<void>((resolve) => { restore = resolve; });
    workspaceContextStoreMock.focusedWorkspaceRef = null;
    const useAppBootstrap = await loadUseAppBootstrap();
    const bootstrap = useAppBootstrap({ workspaceReady });
    const pending = bootstrap.bootstrapCritical();
    await vi.waitFor(() => expect(authStoreMock.checkAuth).toHaveBeenCalled());
    expect(chatStoreMock.refreshSessions).not.toHaveBeenCalled();
    expect(agentStoreMock.loadAgents).not.toHaveBeenCalled();
    expect(agentStoreMock.loadWorkspaceAgents).not.toHaveBeenCalled();
    expect(loadSkillsMock).not.toHaveBeenCalled();
    expect(listen).not.toHaveBeenCalled();
    workspaceContextStoreMock.focusedWorkspaceRef = { checkoutId: "restored", expectedGeneration: 1 };
    restore();
    await pending;
    expect(agentStoreMock.loadAppAgents).toHaveBeenCalledTimes(1);
    expect(agentStoreMock.loadWorkspaceAgents).toHaveBeenCalledWith(workspaceContextStoreMock.focusedWorkspaceRef);
    expect(agentStoreMock.loadAgents).not.toHaveBeenCalled();
    const sessionOrder = chatStoreMock.refreshSessions.mock.invocationCallOrder[0];
    const listenOrder = vi.mocked(listen).mock.invocationCallOrder;
    expect(listenOrder[listenOrder.length - 1]).toBeLessThan(sessionOrder);
    expect(agentStoreMock.loadWorkspaceAgents.mock.invocationCallOrder[0]).toBeLessThan(sessionOrder);
    expect(modelStoreMock.loadLastEffort.mock.invocationCallOrder[0]).toBeLessThan(sessionOrder);
    const subscriptions = vi.mocked(listen).mock.calls.length;
    await bootstrap.registerListeners();
    expect(vi.mocked(listen).mock.calls).toHaveLength(subscriptions);
    bootstrap.cleanup();
  });

  it("does not load business snapshots when workspace recovery fails", async () => {
    const useAppBootstrap = await loadUseAppBootstrap();
    const bootstrap = useAppBootstrap({ workspaceReady: Promise.reject(new Error("Restore failed")) });
    await expect(bootstrap.bootstrapCritical()).rejects.toThrow("Restore failed");
    expect(chatStoreMock.refreshSessions).not.toHaveBeenCalled();
    expect(loadSkillsMock).not.toHaveBeenCalled();
  });

  it("allows first launch without a selected workspace", async () => {
    workspaceContextStoreMock.focusedWorkspaceRef = null;
    const useAppBootstrap = await loadUseAppBootstrap();
    const bootstrap = useAppBootstrap({ workspaceReady: Promise.resolve() });
    await bootstrap.bootstrapCritical();
    expect(agentStoreMock.loadAgents).toHaveBeenCalledTimes(1);
    expect(agentStoreMock.loadWorkspaceAgents).not.toHaveBeenCalled();
    bootstrap.cleanup();
  });

  it("can warm knowledge after a workspace-less startup and after an epoch change", async () => {
    const callbacks: Array<() => Promise<void>> = [];
    vi.stubGlobal("window", { requestIdleCallback: (callback: () => Promise<void>) => callbacks.push(callback) });
    try {
      const knowledge = await import("../services/knowledge");
      const git = await import("../services/git");
      vi.mocked(knowledge.knowledgeListPage).mockClear();
      vi.mocked(git.gitProbe).mockResolvedValue({ available: false } as any);
      workspaceContextStoreMock.focusedWorkspaceRef = null;
      const useAppBootstrap = await loadUseAppBootstrap();
      const bootstrap = useAppBootstrap();
      bootstrap.preloadTabsInBackground([async () => {}]);
      await callbacks.shift()!();
      expect(knowledge.knowledgeListPage).not.toHaveBeenCalled();
      workspaceContextStoreMock.focusedWorkspaceRef = {
        checkoutId: "warmup", expectedGeneration: 1, expectedMaterializationEpoch: 1,
      };
      await nextTick();
      bootstrap.preloadTabsInBackground([async () => {}]);
      await callbacks.shift()!();
      expect(knowledge.knowledgeListPage).toHaveBeenCalledTimes(1);
      workspaceContextStoreMock.focusedWorkspaceRef.expectedMaterializationEpoch = 2;
      await nextTick();
      bootstrap.preloadTabsInBackground([async () => {}]);
      await callbacks.shift()!();
      expect(knowledge.knowledgeListPage).toHaveBeenCalledTimes(2);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("invalidates skill manifests for a background editor's checkout", async () => {
    const handlers = new Map<string, (event: { payload: any }) => void>();
    vi.mocked(listen).mockImplementation(async (name, handler) => {
      handlers.set(name, (event) => handler({ event: name, id: 0, payload: event.payload }));
      return () => {};
    });
    const useAppBootstrap = await loadUseAppBootstrap();
    const bootstrap = useAppBootstrap();
    await bootstrap.registerListeners();
    handlers.get("locus://workspace-event")?.({ payload: {
      eventName: "knowledge-changed", streamRevision: 1, projectId: "project-background",
      checkoutId: "background", workspaceGeneration: 3, materializationEpoch: 2,
      payload: { docType: "skill", workingDir: "F:/Background", source: "knowledge_edit" },
    } });
    expect(invalidateSkills).toHaveBeenCalledWith({
      checkoutId: "background", expectedGeneration: 3, expectedMaterializationEpoch: 2,
    });
    expect(loadSkillsMock).not.toHaveBeenCalled();
    bootstrap.cleanup();
  });

  it("shows sticky startup banners when auth restore fails", async () => {
    authStoreMock.checkAuth.mockResolvedValue([
      {
        target: "providers",
        error: {
          code: "providers_failed",
          message: "keychain unavailable",
          retryable: false,
          severity: "error",
        },
      },
      {
        target: "codex",
        error: {
          code: "codex_failed",
          message: "device auth missing",
          retryable: false,
          severity: "error",
        },
      },
    ]);

    const useAppBootstrap = await loadUseAppBootstrap();
    const { bootstrapCritical } = useAppBootstrap();

    await bootstrapCritical();

    expect(notificationStoreMock.addNotice).toHaveBeenNthCalledWith(
      1,
      "error",
      expect.stringContaining("keychain unavailable"),
      expect.objectContaining({
        code: "providers_failed",
        operation: "startup-auth-providers",
        sticky: true,
        replaceOperation: true,
      }),
    );
    expect(notificationStoreMock.addNotice).toHaveBeenNthCalledWith(
      2,
      "error",
      expect.stringContaining("device auth missing"),
      expect.objectContaining({
        code: "codex_failed",
        operation: "startup-auth-codex",
        sticky: true,
        replaceOperation: true,
      }),
    );
  });

  it("treats missing auth failure results as an empty list", async () => {
    authStoreMock.checkAuth.mockResolvedValue(undefined);

    const useAppBootstrap = await loadUseAppBootstrap();
    const { bootstrapCritical } = useAppBootstrap();

    await expect(bootstrapCritical()).resolves.toBeUndefined();
    expect(notificationStoreMock.addNotice).not.toHaveBeenCalled();
  });

  it("loads the global tool permission mode before auth unlocks the main shell", async () => {
    const useAppBootstrap = await loadUseAppBootstrap();
    const { bootstrapCritical } = useAppBootstrap();

    await bootstrapCritical();

    expect(chatStoreMock.loadToolPermissionMode).toHaveBeenCalledTimes(1);
    expect(modelStoreMock.loadLastEffort).toHaveBeenCalledTimes(1);
    // Session tabs mount once auth unlocks the shell; they need the saved default.
    expect(
      modelStoreMock.loadLastEffort.mock.invocationCallOrder[0],
    ).toBeLessThan(authStoreMock.checkAuth.mock.invocationCallOrder[0]);
    expect(
      chatStoreMock.loadToolPermissionMode.mock.invocationCallOrder[0],
    ).toBeLessThan(authStoreMock.checkAuth.mock.invocationCallOrder[0]);
  });

  it("auto-opens the lexical progress window only once per rebuild run", async () => {
    projectStoreMock.workingDir = "F:/Project";

    const eventModule = await import("@tauri-apps/api/event");
    const knowledgeModule = await import("../services/knowledge");
    const progressWindowModule =
      await import("../services/knowledgeLexicalProgressWindow");
    const handlers = new Map<string, (event: { payload: any }) => void>();

    (
      eventModule.listen as unknown as ReturnType<typeof vi.fn>
    ).mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );
    (
      progressWindowModule.shouldAutoOpenKnowledgeLexicalProgressWindow as unknown as ReturnType<
        typeof vi.fn
      >
    ).mockReturnValue(true);
    (
      progressWindowModule.getKnowledgeLexicalProgressRunKey as unknown as ReturnType<
        typeof vi.fn
      >
    ).mockImplementation(
      (
        status:
          | { running?: boolean; startedAt?: string | null }
          | null
          | undefined,
      ) => (status?.running ? (status.startedAt ?? "active") : ""),
    );

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners, cleanup } = useAppBootstrap();
    await registerListeners();

    const lexicalStatusHandler = handlers.get("locus://workspace-event");
    expect(lexicalStatusHandler).toBeTypeOf("function");
    expect(
      knowledgeModule.knowledgeGetLexicalRebuildStatus,
    ).not.toHaveBeenCalled();

    lexicalStatusHandler?.({
      payload: {
        eventName: "knowledge-lexical-rebuild-status",
        streamRevision: 1,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          running: true,
          stage: "preparing",
          detail: "Preparing docs",
          currentFile: null,
          processedDocs: 24,
          totalDocs: 4096,
          error: null,
          startedAt: "2026-04-16T00:00:00Z",
          completedAt: null,
        },
      },
    });
    await Promise.resolve();
    expect(
      progressWindowModule.openKnowledgeLexicalProgressWindow,
    ).toHaveBeenCalledTimes(1);

    lexicalStatusHandler?.({
      payload: {
        eventName: "knowledge-lexical-rebuild-status",
        streamRevision: 2,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          running: true,
          stage: "committing",
          detail: "Committing docs",
          currentFile: null,
          processedDocs: 4096,
          totalDocs: 4096,
          error: null,
          startedAt: "2026-04-16T00:00:00Z",
          completedAt: null,
        },
      },
    });
    await Promise.resolve();
    expect(
      progressWindowModule.openKnowledgeLexicalProgressWindow,
    ).toHaveBeenCalledTimes(1);

    cleanup();
  });

  it("reloads skills when knowledge changes can affect slash commands", async () => {
    projectStoreMock.workingDir = "F:/Project";
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();

    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();
    loadSkillsMock.mockClear();

    const knowledgeChangedHandler = handlers.get("locus://workspace-event");
    expect(knowledgeChangedHandler).toBeTypeOf("function");

    knowledgeChangedHandler?.({
      payload: {
        eventName: "knowledge-changed",
        streamRevision: 1,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          workingDir: "F:/Project",
          source: "create_skill_scaffold",
          changedAt: 1,
        },
      },
    });
    expect(loadSkillsMock).toHaveBeenCalledTimes(1);
    expect(loadSkillsMock).toHaveBeenLastCalledWith({ force: true });

    knowledgeChangedHandler?.({
      payload: {
        eventName: "knowledge-changed",
        streamRevision: 2,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          workingDir: "F:/Other",
          source: "delete_skill_package",
          changedAt: 2,
        },
      },
    });
    expect(loadSkillsMock).toHaveBeenCalledTimes(1);

    knowledgeChangedHandler?.({
      payload: {
        eventName: "knowledge-changed",
        streamRevision: 3,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          workingDir: "F:/Project",
          source: "knowledge_edit",
          changedAt: 3,
          docType: "reference",
        },
      },
    });
    expect(loadSkillsMock).toHaveBeenCalledTimes(1);

    knowledgeChangedHandler?.({
      payload: {
        eventName: "knowledge-changed",
        streamRevision: 4,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          workingDir: "F:/Project",
          source: "plugin_registry_install",
          changedAt: 4,
        },
      },
    });
    expect(loadSkillsMock).toHaveBeenCalledTimes(2);
    expect(loadSkillsMock).toHaveBeenLastCalledWith({ force: true });

    knowledgeChangedHandler?.({
      payload: {
        eventName: "knowledge-changed",
        streamRevision: 5,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          workingDir: "F:/Project",
          source: "knowledge_fs_watcher",
          changedAt: 5,
          docType: "skill",
          targetKind: "document",
          changeKind: "structure",
        },
      },
    });
    expect(loadSkillsMock).toHaveBeenCalledTimes(3);
    expect(loadSkillsMock).toHaveBeenLastCalledWith({ force: true });
  });

  it("does not project a workspace event rejected by the scoped revision reducer", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();
    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );
    workspaceContextStoreMock.applyWorkspaceEvent.mockReturnValue(false);

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();
    handlers.get("locus://workspace-event")?.({
      payload: {
        eventName: "unity-connection-status",
        streamRevision: 4,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: true,
      },
    });

    expect(workspaceContextStoreMock.applyWorkspaceEvent).toHaveBeenCalledTimes(1);
    expect(projectStoreMock.handleUnityConnectionStatus).not.toHaveBeenCalled();
  });

  it("reloads agents and skills when installed plugins change", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();

    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();
    agentStoreMock.loadWorkspaceAgents.mockClear();
    loadSkillsMock.mockClear();

    const pluginsChangedHandler = handlers.get("plugins-changed");
    expect(pluginsChangedHandler).toBeTypeOf("function");

    pluginsChangedHandler?.({ payload: undefined });
    expect(agentStoreMock.loadAppAgents).toHaveBeenCalledTimes(1);
    expect(agentStoreMock.loadWorkspaceAgents).toHaveBeenCalledTimes(1);
    expect(invalidateSkills).toHaveBeenCalledExactlyOnceWith();

    agentStoreMock.loadWorkspaceAgents.mockClear();
    loadSkillsMock.mockClear();
    const agentsChangedHandler = handlers.get("agents-changed");
    expect(agentsChangedHandler).toBeTypeOf("function");
    agentsChangedHandler?.({ payload: undefined });
    expect(agentStoreMock.loadAppAgents).toHaveBeenCalledTimes(2);
    expect(agentStoreMock.loadWorkspaceAgents).toHaveBeenCalledTimes(1);
    expect(loadSkillsMock).not.toHaveBeenCalled();
  });

  it("can keep a standalone chat window pinned to its own session", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const subscribedEvents: string[] = [];

    listenMock.mockImplementation(async (name: string) => {
      subscribedEvents.push(name);
      return vi.fn();
    });

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap({
      syncActiveSessionSelection: false,
    });
    await registerListeners();

    expect(subscribedEvents).not.toContain("active-session-selection-changed");
    expect(subscribedEvents).toContain("stream-event");
    expect(subscribedEvents).toContain("async-task-updated");
    expect(subscribedEvents).toContain("locus://workspace-event");
    expect(subscribedEvents).not.toContain("session-content-changed");
    expect(subscribedEvents).toContain("session-execution-state-changed");
  });

  it("hands external script opens to whichever window is currently primary", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();
    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );
    uiStoreMock.stageExternalScriptOpen = vi.fn();
    uiStoreMock.setPage = vi.fn();

    let primary = false;
    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap({ handleExternalScriptOpen: () => primary });
    await registerListeners();

    const openScript = () => handlers.get("locus://workspace-event")?.({
      payload: {
        eventName: "locus-open-script",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: { projectPath: "C:/Project", assetPath: "Assets/A.cs", line: 3, column: 2 },
      },
    });

    openScript();
    expect(uiStoreMock.stageExternalScriptOpen).not.toHaveBeenCalled();

    // The window that held the duty closed and this one was promoted.
    primary = true;
    openScript();
    expect(uiStoreMock.stageExternalScriptOpen).toHaveBeenCalledExactlyOnceWith({
      projectPath: "C:/Project",
      assetPath: "Assets/A.cs",
      line: 3,
      column: 2,
    });
    expect(uiStoreMock.setPage).toHaveBeenCalledWith("development");
  });

  it("publishes routed session events before focused-workspace projection", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();
    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );
    const { subscribeSessionStreamEvents } = await import("../services/sessionStreamEventHub");
    const routedListener = vi.fn();
    const unsubscribe = subscribeSessionStreamEvents(routedListener);

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();

    handlers.get("locus://workspace-event")?.({
      payload: {
        eventName: "stream-event",
        streamRevision: 1,
        projectId: "project-other",
        checkoutId: "checkout-other",
        workspaceGeneration: 9,
        payload: {
          type: "runStart",
          sessionId: "session-other",
          runId: "run-other",
        },
      },
    });

    expect(routedListener).toHaveBeenCalledWith({
      event: expect.objectContaining({
        type: "runStart",
        sessionId: "session-other",
      }),
      source: {
        kind: "workspace",
        projectId: "project-other",
        checkoutId: "checkout-other",
        workspaceGeneration: 9,
        streamRevision: 1,
      },
    });
    expect(chatStoreMock.handleStreamEvent).not.toHaveBeenCalled();
    unsubscribe();
  });

  it("applies execution-state changes only through the active-session store", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();

    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();

    handlers.get("session-execution-state-changed")?.({
      payload: {
        sessionId: "session-1",
        modelId: "openai/gpt-5.6-sol",
        effort: "xhigh",
        fastMode: true,
        multiAgentEnabled: true,
      },
    });

    expect(chatStoreMock.applyActiveSessionExecutionState).toHaveBeenCalledWith(
      "session-1",
      "openai/gpt-5.6-sol",
      "xhigh",
      true,
      true,
    );
  });

  it("shows a cancellable blocker and clears the sticky warning when the workspace wait ends", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();

    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );
    chatStoreMock.sessions = [
      { id: "session-waiting", title: "Waiting task" },
      { id: "session-holder", title: "Running task" },
    ];

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();

    const handler = handlers.get("locus://workspace-event");
    expect(handler).toBeTypeOf("function");
    const payload = {
      active: true,
      sessionId: "session-waiting",
      runId: "run-waiting",
      iteration: 2,
      mode: "write",
      waitedMs: 30_500,
      tools: ["edit", "write"],
      blockers: [{
        sessionId: "session-holder",
        runId: "async:task_internal",
        taskLabel: "t4 · Asset build",
        mode: "parallel_opaque",
        heldMs: 31_000,
        tools: ["unity_execute"],
      }],
    };
    handler?.({
      payload: {
        eventName: "workspace-execution-lock-diagnostic",
        streamRevision: 1,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload,
      },
    });

    expect(notificationStoreMock.addNotice).toHaveBeenCalledWith(
      "warning",
      expect.stringContaining("Waiting task"),
      expect.objectContaining({
        code: "workspace_lock_wait",
        operation: "workspace-lock-wait:session-waiting",
        sticky: true,
        replaceOperation: true,
      }),
    );
    const [, message, options] = notificationStoreMock.addNotice.mock.calls[0];
    expect(message).toContain("Running task");
    expect(message).toContain("t4 · Asset build");
    expect(message).toContain("31");
    const { confirm } = await import("@tauri-apps/plugin-dialog");
    const { cancelBackgroundTask } = await import("../services/asyncTasks");
    vi.mocked(confirm).mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    await options.actions[0].run();
    expect(cancelBackgroundTask).not.toHaveBeenCalled();
    await options.actions[0].run();
    expect(cancelBackgroundTask).toHaveBeenCalledWith("session-holder", "task_internal");

    handler?.({
      payload: {
        eventName: "workspace-execution-lock-diagnostic",
        streamRevision: 2,
        projectId: "project-test",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: { ...payload, active: false, waitedMs: 31_250 },
      },
    });
    expect(notificationStoreMock.clearByOperation).toHaveBeenCalledWith(
      "workspace-lock-wait:session-waiting",
    );
  });

  it("refreshes the active session when session content changes in the current workspace", async () => {
    projectStoreMock.workingDir = "F:/Project";
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();

    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();

    const sessionChangedHandler = handlers.get("locus://workspace-event");
    expect(sessionChangedHandler).toBeTypeOf("function");

    sessionChangedHandler?.({
      payload: {
        eventName: "session-content-changed",
        checkoutId: "checkout-test",
        workspaceGeneration: 7,
        payload: {
          workingDir: "F:/Project",
          sessionId: "session-1",
          source: "undo_perform",
          changedAt: 1,
        },
      },
    });

    expect(chatStoreMock.refreshSessionAfterExternalChange).toHaveBeenCalledWith("session-1");

    sessionChangedHandler?.({
      payload: {
        eventName: "session-content-changed",
        checkoutId: "checkout-other",
        workspaceGeneration: 7,
        payload: {
          workingDir: "F:/Other",
          sessionId: "session-2",
          source: "undo_perform",
          changedAt: 2,
        },
      },
    });

    expect(chatStoreMock.refreshSessionAfterExternalChange).toHaveBeenCalledTimes(1);
  });

  it("dispatches system notifications only after the chat store accepts a stream event", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();

    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );

    chatStoreMock.sessions = [{ id: "session-1", title: "Session A" }];

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();

    const streamHandler = handlers.get("stream-event");
    expect(streamHandler).toBeTypeOf("function");

    streamHandler?.({
      payload: {
        type: "done",
        runId: "run-1",
        sessionId: "session-1",
        messageId: "message-1",
        fullText: "Completed response",
      },
    });

    expect(chatStoreMock.handleStreamEvent).toHaveBeenCalledTimes(1);
    expect(maybeNotifyStreamEventMock).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "done",
        runId: "run-1",
        sessionId: "session-1",
      }),
      { sessionTitle: "Session A" },
    );

    maybeNotifyStreamEventMock.mockClear();
    chatStoreMock.sessions = [
      { id: "session-1", title: "Session A" },
      {
        id: "session-child-1",
        title: "Explorer",
        parentSessionId: "session-1",
      },
    ];

    streamHandler?.({
      payload: {
        type: "done",
        runId: "run-child-1",
        sessionId: "session-child-1",
        messageId: "message-child-1",
        fullText: "Child response",
      },
    });

    expect(maybeNotifyStreamEventMock).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "done",
        runId: "run-child-1",
        sessionId: "session-child-1",
      }),
      { sessionTitle: "Explorer", isSubagent: true },
    );

    maybeNotifyStreamEventMock.mockClear();
    chatStoreMock.handleStreamEvent.mockReturnValue(false);

    streamHandler?.({
      payload: {
        type: "error",
        runId: "run-2",
        sessionId: "session-1",
        error: {
          code: "failed",
          message: "nope",
          retryable: false,
          severity: "error",
        },
      },
    });

    expect(maybeNotifyStreamEventMock).not.toHaveBeenCalled();
  });

  it.each([99999, undefined])("uses backend cache-miss amounts without recomputing from Input (%s)", async (amount) => {
    const eventModule = await import("@tauri-apps/api/event");
    const handlers = new Map<string, (event: { payload: any }) => void>();
    vi.mocked(eventModule.listen).mockImplementation(async (name, handler) => {
      handlers.set(name as string, handler as (event: { payload: any }) => void);
      return vi.fn<() => void>();
    });
    chatStoreMock.sessions = [{ id: "session-1", title: "Greeting" }];
    displaySettingsMock.cacheInvalidationWarningsEnabled = true;
    const useAppBootstrap = await loadUseAppBootstrap();
    await useAppBootstrap().registerListeners();
    handlers.get("stream-event")?.({ payload: {
      type: "usageUpdate", runId: "run-cache", sessionId: "session-1",
      inputTokens: 5, outputTokens: 10, cacheReadTokens: 0, cacheWriteTokens: 101000,
      cacheInvalidated: true, cacheBaselineTokens: 100000, cacheExcessInputTokens: amount,
      cacheInvalidationReason: "uncached_prefix_exceeds_threshold",
      totalInputTokens: 5, totalOutputTokens: 10, totalCacheReadTokens: 0, totalCacheWriteTokens: 101000,
      timedOutputTokens: 10, modelActiveDurationMs: 100, totalCostUsd: 0, pricedRounds: 0,
      contextTokens: 101005, contextLimit: 200000,
    } });
    expect(notificationStoreMock.addNotice).toHaveBeenCalledWith("warning",
      `notifications.cacheInvalidationWarning: Greeting chat.contextStats.cacheReason.uncachedPrefixExceeded 100000 ${amount ?? "chat.contextStats.unavailable"}`,
      { code: "prompt_cache_miss", operation: "prompt-cache-miss:run-cache", replaceOperation: true });
  });

  it("warns once for a server-reported cache invalidation", async () => {
    const eventModule = await import("@tauri-apps/api/event");
    const listenMock = eventModule.listen as unknown as ReturnType<typeof vi.fn>;
    const handlers = new Map<string, (event: { payload: any }) => void>();

    listenMock.mockImplementation(
      async (name: string, handler: (event: { payload: any }) => void) => {
        handlers.set(name, handler);
        return vi.fn();
      },
    );

    chatStoreMock.sessions = [{ id: "session-1", title: "Greeting" }];
    displaySettingsMock.cacheInvalidationWarningsEnabled = true;

    const useAppBootstrap = await loadUseAppBootstrap();
    const { registerListeners } = useAppBootstrap();
    await registerListeners();

    const streamHandler = handlers.get("stream-event");
    streamHandler?.({
      payload: {
        type: "usageUpdate",
        runId: "run-1",
        sessionId: "session-1",
        inputTokens: 900,
        outputTokens: 10,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        cacheInvalidated: true,
        cacheBaselineTokens: 142,
        cacheExcessInputTokens: 142,
        cacheInvalidationReason: "model_changed",
        totalInputTokens: 900,
        totalOutputTokens: 10,
        totalCacheReadTokens: 0,
        totalCacheWriteTokens: 0,
        timedOutputTokens: 10,
        modelActiveDurationMs: 100,
        totalCostUsd: 0,
        pricedRounds: 0,
        contextTokens: 910,
        contextLimit: 128000,
      },
    });

    expect(notificationStoreMock.addNotice).toHaveBeenCalledWith(
      "warning",
      "notifications.cacheInvalidationWarning: Greeting chat.contextStats.cacheReason.modelChanged 142 142",
      {
        code: "prompt_cache_miss",
        operation: "prompt-cache-miss:run-1",
        replaceOperation: true,
      },
    );

    notificationStoreMock.addNotice.mockClear();
    for (const event of [
      { cacheInvalidated: false, cacheBaselineTokens: 142, cacheReadTokens: 0 },
      { cacheInvalidated: false, cacheBaselineTokens: 142, cacheReadTokens: 142 },
      { cacheInvalidated: false, cacheBaselineTokens: 0, cacheReadTokens: 0 },
    ]) {
      streamHandler?.({
        payload: {
          type: "usageUpdate",
          runId: crypto.randomUUID(),
          sessionId: "session-1",
          inputTokens: 1,
          outputTokens: 1,
          cacheWriteTokens: 0,
          totalInputTokens: 1,
          totalOutputTokens: 1,
          totalCacheReadTokens: event.cacheReadTokens,
          totalCacheWriteTokens: 0,
          timedOutputTokens: 1,
          modelActiveDurationMs: 1,
          totalCostUsd: 0,
          pricedRounds: 0,
          contextTokens: 2,
          contextLimit: 128000,
          ...event,
        },
      });
    }
    expect(notificationStoreMock.addNotice).not.toHaveBeenCalled();
  });
});
