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
  bodyHtml: `<div>
    <img src="https://cdn.example/hero.png" alt="Hero" />
    <p>Visit <a href="https://evil.example/steal">https://bank.example/login</a></p>
  </div>`,
  date: 1_765_000_000,
  sizeBytes: 2048,
  isRead: true,
  isStarred: false,
  hasAttachments: true,
  attachments: [
    {
      id: 1,
      messageId: 7,
      filename: "invoice.exe",
      contentType: "application/octet-stream",
      sizeBytes: 42_000,
      isInline: false,
      isHighRisk: true,
    },
  ],
};

describe("MessageReader", () => {
  it("enforces sandbox='', blocks remote images, flags spoofed links, and warns on high-risk attachments", async () => {
    vi.spyOn(api, "getMessageDetail").mockResolvedValueOnce(sampleMessage);
    const openUrlSpy = vi
      .spyOn(api, "openExternalUrl")
      .mockResolvedValueOnce(undefined);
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

    // Strictly sandboxed iframe with empty sandbox attribute
    const iframe = screen.getByTitle("Email content 7");
    expect(iframe).toHaveAttribute("sandbox", "");

    // Phishing link banner shown
    expect(
      screen.getByText(/Potential phishing link detected/i)
    ).toBeInTheDocument();

    // Clicking spoofed link requires explicit confirmation before opening in system browser
    fireEvent.click(screen.getByRole("button", { name: /evil\.example/i }));
    expect(openUrlSpy).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Open in browser" }));
    expect(openUrlSpy).toHaveBeenCalledWith("https://evil.example/steal");

    // Clicking high-risk attachment shows explicit warning banner
    fireEvent.click(screen.getByRole("button", { name: /invoice\.exe/i }));
    expect(screen.getByText(/High-risk attachment:/i)).toBeInTheDocument();

    // Remote image opt-in
    fireEvent.click(screen.getByRole("button", { name: "Load images" }));
    expect(
      screen.queryByText(/Blocked 1 remote image/i)
    ).not.toBeInTheDocument();

    // Per-tab light/dark override toggles from Auto (dark) -> light
    fireEvent.click(screen.getByText(/Email: Auto \(dark\)/i));
    expect(onChangeThemeOverride).toHaveBeenCalledWith("light");
  });
});
