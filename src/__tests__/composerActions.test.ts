// @vitest-environment jsdom
import { createApp, defineComponent, h, nextTick, reactive } from "vue";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ComposerActions from "../components/chat/ComposerActions.vue";
import { useChatPluginActions } from "../components/chat/useChatPluginActions";
import ReplyJumpButton from "../components/chat/ReplyJumpButton.vue";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(), list: vi.fn(), release: vi.fn(),
  changed: undefined as undefined | (() => Promise<void>),
}));
vi.mock("../services/ipc", () => ({ ipcInvoke: mocks.invoke }));
vi.mock("../services/plugin", () => ({ pluginListInstalled: mocks.list }));
vi.mock("../services/locusRuntime", () => ({
  getLocusRuntime: () => ({
    kind: "tauri",
    subscribe: async (_: string, fn: () => Promise<void>) => {
      mocks.changed = fn;
      return mocks.release;
    },
  }),
}));
vi.mock("../i18n", () => ({ locale: { value: "zh" }, t: (s: string) => s }));

const plugin = {
  id: "test-editor", name: "Test Editor", enabled: true, scope: "app",
  composerActions: [
    { id: "dictate", kind: "voiceTyping", label: "语音输入" },
    { id: "polish", kind: "rewrite", label: "优化提示词" },
  ],
};
const cleanups: Array<() => void> = [];
async function flush() {
  await Promise.resolve();
  await nextTick();
  await nextTick();
}

async function mount() {
  const state = reactive({
    text: "hello 中文 @file", sessionId: "one", model: "openai/gpt-5.4",
    draftKey: "key", workspaceRef: { checkoutId: "project-a" }, disabled: false,
  });
  const el = document.createElement("textarea");
  const host = document.createElement("div");
  document.body.append(el, host);
  el.value = state.text;
  el.addEventListener("input", () => { state.text = el.value; });
  const app = createApp(defineComponent({
    setup() {
      const { editorActions } = useChatPluginActions(() => state.workspaceRef);
      return () => h(ComposerActions, { ...state, actions: editorActions.value, textarea: () => el });
    },
  }));
  app.mount(host);
  cleanups.push(() => { app.unmount(); host.remove(); el.remove(); });
  await flush();
  const buttons = () => Array.from(host.querySelectorAll("button"));
  return { host, el, state, buttons };
}

beforeEach(() => {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Windows NT 10.0");
  mocks.invoke.mockReset();
  mocks.list.mockReset().mockResolvedValue([plugin]);
});
afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("composer actions", () => {
  it("keeps reply navigation outside the editor and follows plugin enablement", async () => {
    vi.stubGlobal("CSS", { escape: (s: string) => s });
    const installed = {
      id: "test-navigation", name: "Test Navigation", enabled: true, scope: "app",
      composerActions: [{ id: "start", kind: "jumpToReply", label: "回到本次回复开头" }],
    };
    mocks.list.mockResolvedValue([installed, plugin]);
    const el = document.createElement("div");
    const host = document.createElement("div");
    el.innerHTML = '<div><div data-render-part-scope="history" data-render-part-kind="text" data-render-part-key="answer"></div></div>';
    document.body.append(el, host);
    Object.defineProperty(el, "clientHeight", { value: 500 });
    el.getBoundingClientRect = () => new DOMRect(0, 100, 600, 500);
    const reply = el.querySelector<HTMLElement>("[data-render-part-key]")!;
    reply.getBoundingClientRect = () => new DOMRect(0, 300 - el.scrollTop, 570, 900);
    const jump = vi.fn((top: number) => { el.scrollTop = top; });
    const app = createApp(defineComponent({
      setup() {
        const { replyAction, editorActions } = useChatPluginActions(() => ({ checkoutId: "a" }));
        return () => h("div", { "data-editor-count": editorActions.value.length }, [
          replyAction.value && h(ReplyJumpButton, {
            action: replyAction.value, scrollElement: el, partKey: "answer", onJump: jump,
          }),
        ]);
      },
    }));
    app.mount(host);
    cleanups.push(() => { app.unmount(); host.remove(); el.remove(); });
    await flush();
    const button = () => host.querySelector("button");
    expect(host.firstElementChild?.getAttribute("data-editor-count")).toBe("2");
    expect(button()).toBeNull();
    el.scrollTop = 600;
    el.dispatchEvent(new Event("scroll"));
    await flush();
    expect(button()?.title).toBe("回到本次回复开头");
    button()!.click();
    await flush();
    expect(jump).toHaveBeenCalledWith(184);
    expect(button()).toBeNull();
    el.scrollTop = 500;
    el.dispatchEvent(new Event("scroll"));
    await flush();
    expect(button()).not.toBeNull();
    mocks.list.mockResolvedValue([{ ...installed, enabled: false }, plugin]);
    await mocks.changed!();
    await flush();
    expect(button()).toBeNull();
    expect(host.firstElementChild?.getAttribute("data-editor-count")).toBe("2");
    expect(mocks.invoke).not.toHaveBeenCalled();
  });

  it("loads only enabled actions and follows plugin events", async () => {
    const { buttons } = await mount();
    expect(buttons().map(b => b.getAttribute("aria-label"))).toEqual(["语音输入", "优化提示词"]);
    mocks.list.mockResolvedValue([{ ...plugin, enabled: false }]);
    await mocks.changed!();
    await flush();
    expect(buttons()).toHaveLength(0);
    expect(mocks.invoke).not.toHaveBeenCalled();
  });

  it("targets the existing input and preserves its caret before calling Windows", async () => {
    const { el, buttons } = await mount();
    el.setSelectionRange(2, 2);
    mocks.invoke.mockImplementationOnce(async () => {
      expect(document.activeElement).toBe(el);
      expect(el.selectionStart).toBe(2);
    });
    buttons()[0]!.click();
    expect(mocks.invoke).toHaveBeenCalledWith("composer_voice_typing");
  });

  it("sends only the selected text, preserves surrounding content and supports undo", async () => {
    const { el, state, buttons } = await mount();
    el.setSelectionRange(6, 8);
    mocks.invoke.mockResolvedValue("中文示例");
    buttons()[1]!.click();
    await flush();
    expect(mocks.invoke).toHaveBeenCalledWith("composer_rewrite", {
      workspaceRef: state.workspaceRef, model: state.model, scope: "app",
      pluginId: "test-editor", actionId: "polish", text: "中文",
    });
    expect(state.text).toBe("hello 中文示例 @file");
    buttons()[0]!.click();
    await flush();
    expect(state.text).toBe("hello 中文 @file");
    expect([el.selectionStart, el.selectionEnd]).toEqual([6, 8]);
    expect(mocks.invoke).toHaveBeenCalledTimes(1);
  });

  it.each(["session", "workspace", "draft", "typing", "model", "cancel", "plugin"])(
    "discards late responses after a change to %s", async change => {
      const { state, el, buttons } = await mount();
      let resolve!: (s: string) => void;
      mocks.invoke.mockImplementation(() => new Promise<string>(r => { resolve = r; }));
      buttons()[1]!.click();
      await flush();
      expect(mocks.invoke).toHaveBeenCalledWith("composer_rewrite", expect.objectContaining({ text: state.text }));
      if (change === "session") state.sessionId = "other";
      if (change === "workspace") state.workspaceRef.checkoutId = "project-b";
      if (change === "draft") state.draftKey = "new";
      if (change === "typing") el.value = state.text = "updated";
      if (change === "model") state.model = "openai/other";
      if (change === "cancel") buttons()[1]!.click();
      if (change === "plugin") await mocks.changed!();
      await flush();
      resolve("stale");
      await flush();
      expect(el.value).toBe(change === "typing" ? "updated" : "hello 中文 @file");
    });

  it("never clears the draft on failure or empty output", async () => {
    const { el, buttons, host } = await mount();
    mocks.invoke.mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce("  ");
    for (let i = 0; i < 2; ++i) {
      buttons()[1]!.click();
      await flush();
      expect(el.value).toBe("hello 中文 @file");
      expect(host.querySelector("[role=status]")?.textContent).toContain("failed");
    }
  });
});
