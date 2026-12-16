
import { describe, expect, it } from "vitest";
import type { ChatMessage } from "../types";
import {
  buildChatTurnNavigationItems,
  findActiveChatTurnIds,
  latestReplyStartKey,
  normalizeChatTurnPreview,
} from "../components/chat/chatTurnNavigation";

function message(
  id: string,
  role: ChatMessage["role"],
  content: string,
): ChatMessage {
  return { id, role, content, createdAt: 0 };
}

describe("chat turn navigation", () => {
  it("jumps to the first contiguous fragment after the last tool call", () => {
    const progress = { type: "content", key: "plan", itemId: "a", content: "Checking" };
    const tool = { type: "toolCalls", key: "work", itemId: "a" };
    const answer = { ...progress, key: "answer", content: "Summary" };
    const tail = { ...answer, key: "tail", content: "Details" };
    expect(latestReplyStartKey([progress, tool, answer, tail])).toBe("answer");
    expect(latestReplyStartKey([progress, { ...answer, itemId: "b" }])).toBe("answer");
    expect(latestReplyStartKey([progress, tool, { ...tail, content: " " }])).toBeNull();
    expect(latestReplyStartKey([progress, tool])).toBeNull();
    expect(latestReplyStartKey([])).toBeNull();
  });

  it("keeps every user turn and pairs it with the first following response", () => {
    const items = buildChatTurnNavigationItems([
      message("u1", "user", "First prompt"),
      message("t1", "tool", "tool output"),
      message("a1", "assistant", "First response"),
      message("a2", "assistant", "Later response"),
      message("u2", "user", "Second prompt"),
      message("a3", "assistant", "Second response"),
      message("u3", "user", "Third prompt"),
    ]);

    expect(items).toEqual([
      { id: "u1", prompt: "First prompt", response: "First response" },
      { id: "u2", prompt: "Second prompt", response: "Second response" },
      { id: "u3", prompt: "Third prompt", response: "" },
    ]);
  });

  it("marks every turn range intersecting the viewport", () => {
    const anchors = [
      { id: "u1", start: 0 },
      { id: "u2", start: 100 },
      { id: "u3", start: 200 },
    ];

    expect(findActiveChatTurnIds(anchors, 100, 200, 300)).toEqual(["u2"]);
    expect(findActiveChatTurnIds(anchors, 80, 220, 300)).toEqual(["u1", "u2", "u3"]);
    expect(findActiveChatTurnIds(anchors, 340, 400, 400)).toEqual(["u3"]);
  });

  it("keeps the complete user turn index while deferring unloaded previews", () => {
    const items = buildChatTurnNavigationItems(
      [
        message("u3", "user", "Third prompt"),
        message("a3", "assistant", "Third response"),
      ],
      ["u1", "u2", "u3"],
    );

    expect(items).toEqual([
      { id: "u1", prompt: "", response: "", deferred: true },
      { id: "u2", prompt: "", response: "", deferred: true },
      { id: "u3", prompt: "Third prompt", response: "Third response" },
    ]);
    expect(normalizeChatTurnPreview({
      messageId: "u1",
      prompt: "<system-reminder>hidden</system-reminder>\nFirst prompt",
      response: "First response",
    })).toEqual({ id: "u1", prompt: "First prompt", response: "First response" });
  });

  it("keeps image turns and excludes internal reminder turns from navigation", () => {
    const image = { mimeType: "image/png", data: "aW1hZ2U=" };
    const internalReminder: ChatMessage = {
      ...message("internal", "user", ""),
      promptSuffix: "<system-reminder>internal</system-reminder>",
    };
    const items = buildChatTurnNavigationItems([
      { ...message("image", "user", ""), images: [image] },
      internalReminder,
      message("compact", "user", "## Context Handoff\n\nContext compacted."),
      message("a1", "assistant", "Image response"),
      message("u2", "user", "Next prompt"),
    ]);

    expect(items).toEqual([
      { id: "image", prompt: "", response: "Image response", images: [image] },
      { id: "u2", prompt: "Next prompt", response: "" },
    ]);
    expect(normalizeChatTurnPreview({
      messageId: "image",
      prompt: "",
      response: "Image response",
      images: [image],
    })).toEqual({
      id: "image",
      prompt: "",
      response: "Image response",
      images: [image],
    });
  });
});
