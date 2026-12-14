import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { TabBar } from "./TabBar";
import type { OpenTab } from "../types/mail";

describe("TabBar", () => {
  const tabs: OpenTab[] = [
    { id: "inbox", kind: "inbox", title: "Inbox" },
    {
      id: "msg-42",
      kind: "message",
      title: "Q4 Infrastructure Review",
      messageId: 42,
      accountId: 1,
      threadId: "thr-1",
      themeOverride: "inherit",
    },
  ];

  it("keeps Inbox pinned without a close button and allows closing message tabs", () => {
    const onSelect = vi.fn();
    const onClose = vi.fn();

    render(
      <TabBar
        tabs={tabs}
        activeTabId="inbox"
        onSelectTab={onSelect}
        onCloseTab={onClose}
      />
    );

    expect(screen.queryByLabelText("Close Inbox")).not.toBeInTheDocument();
    const closeMsg = screen.getByLabelText("Close Q4 Infrastructure Review");
    fireEvent.click(closeMsg);
    expect(onClose).toHaveBeenCalledWith("msg-42");
    expect(onSelect).not.toHaveBeenCalled();

    fireEvent.click(screen.getByText("Q4 Infrastructure Review"));
    expect(onSelect).toHaveBeenCalledWith("msg-42");
  });
});
