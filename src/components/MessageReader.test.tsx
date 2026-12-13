import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { MessageReader } from "./MessageReader";
import { api } from "../lib/api";
import type { MessageDetail } from "../types/mail";

const sampleMessage: MessageDetail = {
  id: 7,
  accountId: 1,
  accountEmail: "alex.chen@gmail.com",
  folderId: 1,
  threadId: "thr-1-7",
  messageIdHeader: "<msg-7@acutis.local>",
  fromName: "Elena Rostova",
  fromAddr: "elena@linear.app",
  toAddrs: "alex.chen@gmail.com",
  ccAddrs: "",
  subject: "Monthly Digest",
  bodyText: "Plain fallback",
  bodyHtml: `<div><img src="https://cdn.example/hero.png" alt="Hero" /><p>Digest content</p></div>`,
  date: 1_765_000_000,
  sizeBytes: 2048,
  isRead: true,
  isStarred: false,
  hasAttachments: false,
  attachments: [],
};

describe("MessageReader", () => {
  it("blocks remote images until Load images is clicked and cycles per-tab theme override", async () => {
    vi.spyOn(api, "getMessageDetail").mockResolvedValueOnce(sampleMessage);
    const onChangeThemeOverride = vi.fn();

    render(
      <MessageReader
        messageId={7}
        accountId={1}
        threadId="thr-1-7"
        threaded={false}
        globalTheme="dark"
        themeOverride="inherit"
        onChangeThemeOverride={onChangeThemeOverride}
        onReply={vi.fn()}
        onToggleRead={vi.fn()}
        onToggleStar={vi.fn()}
        onArchive={vi.fn()}
        onDelete={vi.fn()}
      />
    );

    await waitFor(() => {
      expect(screen.getByText(/Blocked 1 remote image/i)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "Load images" }));
    expect(
      screen.queryByText(/Blocked 1 remote image/i)
    ).not.toBeInTheDocument();

    // Per-tab light/dark override toggles from Auto (dark) -> light
    fireEvent.click(screen.getByText(/Email: Auto \(dark\)/i));
    expect(onChangeThemeOverride).toHaveBeenCalledWith("light");
  });
});
