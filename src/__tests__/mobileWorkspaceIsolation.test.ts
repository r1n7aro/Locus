// @vitest-environment jsdom
import { createApp, nextTick } from "vue";
import { afterEach, expect, it, vi } from "vitest";
import { ipcInvoke } from "../services/ipc";
import type { ProjectContextDescriptor, WorkspaceCheckoutDescriptor } from "../services/project";
import type { SessionSummary } from "../types";
import { checkoutRoot, findListedSession, indexProjects, liveCheckoutRefs, loadProjects, reloadProject } from "../mobile/api";
import HomeScreen from "../mobile/HomeScreen.vue";

const events = vi.hoisted(() => ({ receive: (_event: object) => {} }));
vi.mock("../services/ipc", () => ({ ipcInvoke: vi.fn() }));
vi.mock("../i18n", () => ({ t: (key: string) => key }));
vi.mock("../composables/useFormatters", () => ({ formatSessionTime: () => "" }));
vi.mock("../composables/useDisplaySettings", () => ({ useDisplaySettings: () => ({ state: {} }) }));
vi.mock("../services/sessionAttention", () => ({ reloadSessionAttention: async () => {}, sessionAttention: { value: { sessions: {} } } }));
vi.mock("../services/windowEventInterests", () => ({ watchWindowEventInterests: () => vi.fn() }));
vi.mock("../mobile/events", () => ({ onWorkspaceEvent: (fn: typeof events.receive) => {
  events.receive = fn;
  return vi.fn();
} }));

const projectId = "unity-123456789012345678901234";
function checkout(id: string, scope?: string, managed = false): WorkspaceCheckoutDescriptor {
  const root = "D:/" + id + "/Game";
  return {
    checkoutId: id, projectId, root, normalizedRoot: root, sessionScopeId: scope,
    lastOpenedAt: 1, managedWorktree: managed, available: true,
    runtime: { projectId, checkoutId: id, root, workspaceGeneration: 4, materializationEpoch: 2,
      leaseCount: 1, detectedServices: ["unity"] },
  };
}
const context: ProjectContextDescriptor = { projectId, detectedServices: ["unity"],
  checkouts: [checkout("tree", "git-a", true), checkout("b", "git-b"), checkout("a", "git-a")] };
function session(id: string, owner?: string, target?: string): SessionSummary {
  return { id, title: id, defaultCheckoutId: owner, executionTarget: target ? { checkoutId: target } : null,
    sessionType: "chat", updatedAt: 1, projectId };
}
const invoke = vi.mocked(ipcInvoke);
afterEach(() => {
  vi.useRealTimers();
  invoke.mockReset();
  indexProjects([]);
});

it("isolates identical Unity IDs but follows linked worktrees and ignores foreign targets", async () => {
  invoke.mockResolvedValueOnce([context]).mockResolvedValueOnce([
    session("A", "a", "b"), session("B", "b"), session("linked", "a", "tree"),
    session("tree-only", undefined, "tree"), session("legacy"), session("missing", "gone", "b"),
    { ...session("child", "a"), parentSessionId: "A" },
  ]);
  const entries = await loadProjects();
  indexProjects(entries);
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(new Set(entries.map((entry) => entry.key)).size).toBe(3);
  const a = entries.find((entry) => entry.workspaceRef?.checkoutId === "a")!;
  const b = entries.find((entry) => entry.workspaceRef?.checkoutId === "b")!;
  expect(a.name).toBe("D:/a/Game");
  expect(b.name).toBe("D:/b/Game");
  expect(a.sessions.map((s) => s.id)).toEqual(["A", "linked", "tree-only"]);
  expect(b.sessions.map((s) => s.id)).toEqual(["B"]);
  expect(liveCheckoutRefs(a).map((ref) => ref.checkoutId)).toEqual(["tree", "a"]);
  expect(findListedSession("A")?.workspaceRef?.checkoutId).toBe("a");
  expect(findListedSession("linked")?.workspaceRef).toEqual({
    checkoutId: "tree", expectedGeneration: 4, expectedMaterializationEpoch: 2,
  });
  expect(findListedSession("child")).toBeNull();
  expect(findListedSession("legacy")?.workspaceRef).toBeNull();
  expect(findListedSession("missing")?.workspaceRef).toBeNull();
  expect(checkoutRoot("b")).toBe("D:/b/Game");
  invoke.mockResolvedValueOnce([session("new", "a")]);
  indexProjects(await reloadProject({ ...context, checkouts: [checkout("a", "git-a")] }));
  expect(findListedSession("B")).toBeNull();
  expect(checkoutRoot("b")).toBeNull();
});

it("keeps older Unity hosts isolated while retaining ordinary project grouping", async () => {
  const checkouts = [checkout("left"), { ...checkout("right"), runtime: null }];
  invoke.mockResolvedValueOnce([session("B", "right")]);
  const entries = await reloadProject({ ...context, checkouts });
  expect(entries).toHaveLength(2);
  expect(entries[1]?.workspaceRef).toBeNull();
  expect(entries[1]?.sessions[0]?.id).toBe("B");
  invoke.mockResolvedValueOnce([]);
  expect(await reloadProject({ ...context, projectId: "ordinary", checkouts:
    checkouts.map((item) => ({ ...item, projectId: "ordinary" })) })).toHaveLength(1);
});

it("keeps expansion, new chats and event refresh isolated on the phone home screen", async () => {
  vi.useFakeTimers();
  const sessions = ["a", "b"].flatMap((id) => Array.from({ length: 6 }, (_, i) => session(id + i, id)));
  invoke.mockResolvedValueOnce([context]).mockResolvedValueOnce(sessions);
  const root = document.createElement("div");
  const onNewSession = vi.fn();
  const app = createApp(HomeScreen, { desktopName: "Test", connected: true, refreshToken: 0, onNewSession });
  app.mount(root);
  try {
    await vi.advanceTimersByTimeAsync(1);
    const card = (id: string) => Array.from(root.querySelectorAll("article"))
      .find((node) => node.querySelector("h2")?.textContent === "D:/" + id + "/Game")!;
    card("a").querySelector<HTMLButtonElement>(".m-more")!.click();
    await nextTick();
    expect(card("a").querySelectorAll("li")).toHaveLength(6);
    expect(card("b").querySelectorAll("li")).toHaveLength(5);
    card("b").querySelector<HTMLButtonElement>(".m-pill-button")!.click();
    expect(onNewSession).toHaveBeenCalledWith(expect.objectContaining({ workspaceRef: expect.objectContaining({ checkoutId: "b" }) }));
    invoke.mockResolvedValueOnce([session("b-new", "b"), ...sessions]);
    events.receive({ eventName: "stream-event", projectId, checkoutId: "b", payload: { type: "done" } });
    await vi.advanceTimersByTimeAsync(500);
    expect(card("a").textContent).not.toContain("b-new");
    expect(card("b").textContent).toContain("b-new");
    expect(findListedSession("a1")?.workspaceRef?.checkoutId).toBe("a");
    expect(findListedSession("b-new")?.workspaceRef?.checkoutId).toBe("b");
  } finally {
    app.unmount();
  }
});
