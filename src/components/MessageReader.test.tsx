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
  isPartial: false,
  replyTo: "",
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
  it("enforces sandbox='', blocks remote images, flags spoofed links, and marks high-risk attachments", async () => {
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

    // The backend asks before saving these
    expect(screen.getByRole("button", { name: /invoice\.exe/i })).toHaveAttribute(
      "title",
      expect.stringMatching(/High-risk file type/)
    );

    // Remote image opt-in
    fireEvent.click(screen.getByRole("button", { name: "Load images" }));
    expect(
      screen.queryByText(/Blocked 1 remote image/i)
    ).not.toBeInTheDocument();

    // Per-tab light/dark override toggles from Auto (dark) -> light
    fireEvent.click(screen.getByText(/Email: Auto \(dark\)/i));
    expect(onChangeThemeOverride).toHaveBeenCalledWith("light");
  });

  const reader = (refreshKey = 0, onToggleStar: () => void | Promise<void> = vi.fn()) => (
      <MessageReader
        refreshKey={refreshKey}
        messageId={7}
        accountId={1}
        threadId="thr-1-7"
        threaded={false}
        globalTheme="light"
        themeOverride="inherit"
        onChangeThemeOverride={vi.fn()}
        onReply={vi.fn()}
        onToggleRead={vi.fn()}
        onToggleStar={onToggleStar}
        onArchive={vi.fn()}
        onDelete={vi.fn()}
      />
  );
  const renderReader = () => render(reader());

  it("keeps a star that is still being saved when a refresh reads the old value", async () => {
    const msg = { ...sampleMessage, bodyHtml: null, bodyText: "Before" };
    vi.spyOn(api, "getMessageDetail")
      .mockResolvedValueOnce(msg)
      .mockResolvedValueOnce({ ...msg, bodyText: "Read too early" })
      .mockResolvedValueOnce({ ...msg, bodyText: "Unstarred elsewhere" });
    let saved: () => void = () => {};
    const save = () => new Promise<void>((resolve) => (saved = resolve));

    const view = render(reader(0, save));
    fireEvent.click(await screen.findByTitle("Star"));
    view.rerender(reader(1, save));
    expect(await screen.findByText("Read too early")).toBeInTheDocument();
    expect(screen.getByTitle("Unstar")).toBeInTheDocument();

    // Once saved, changes made elsewhere are shown again.
    saved();
    await new Promise((resolve) => setTimeout(resolve));
    view.rerender(reader(2, save));
    expect(await screen.findByText("Unstarred elsewhere")).toBeInTheDocument();
    expect(screen.getByTitle("Star")).toBeInTheDocument();
  });

  it("completes a message even if mail is synced during the first load", async () => {
    const partial = { ...sampleMessage, bodyHtml: null, bodyText: "Start", isPartial: true };
    const full = { ...partial, bodyText: "The whole text", isPartial: false };
    let load: (m: MessageDetail) => void = () => {};
    vi.spyOn(api, "getMessageDetail")
      .mockReturnValueOnce(new Promise((resolve) => (load = resolve)))
      .mockResolvedValue(partial);
    vi.spyOn(api, "loadFullMessage").mockResolvedValue(full);

    const view = render(reader(0));
    view.rerender(reader(1));
    await new Promise((resolve) => setTimeout(resolve));
    load(partial);
    expect(await screen.findByText("The whole text")).toBeInTheDocument();
  });

  it("shows mail synced while it is open and keeps a flag changed during a download", async () => {
    const partial = { ...sampleMessage, bodyHtml: null, bodyText: "Start", isPartial: true };
    const full = { ...partial, bodyText: "The whole text", isPartial: false };
    let finish: (m: MessageDetail) => void = () => {};
    vi.spyOn(api, "getMessageDetail")
      .mockResolvedValueOnce(partial)
      .mockResolvedValueOnce({ ...full, bodyText: "Synced again", isStarred: true });
    vi.spyOn(api, "loadFullMessage").mockReturnValueOnce(
      new Promise((resolve) => (finish = resolve))
    );

    const view = renderReader();
    fireEvent.click(await screen.findByTitle("Star"));
    finish(full);
    expect(await screen.findByText("The whole text")).toBeInTheDocument();
    expect(screen.getByTitle("Unstar")).toBeInTheDocument();

    view.rerender(reader(1));
    expect(await screen.findByText("Synced again")).toBeInTheDocument();
  });

  it("downloads the rest of a partially synced message when it is opened", async () => {
    const partial = {
      ...sampleMessage,
      bodyHtml: null,
      bodyText: "The beginning",
      isPartial: true,
    };
    vi.spyOn(api, "getMessageDetail").mockResolvedValueOnce(partial);
    const load = vi.spyOn(api, "loadFullMessage").mockResolvedValueOnce({
      ...partial,
      bodyText: "The whole text",
      isPartial: false,
    });

    renderReader();
    expect(await screen.findByText("The whole text")).toBeInTheDocument();
    expect(load).toHaveBeenCalledWith(7);
    expect(screen.queryByText(/Downloading the rest/)).not.toBeInTheDocument();
  });

  it("downloads large messages of a conversation only when asked", async () => {
    const other = {
      ...sampleMessage,
      id: 8,
      bodyHtml: null,
      bodyText: "Another start",
      isPartial: true,
    };
    const load = vi.spyOn(api, "getThreadMessages").mockResolvedValue([sampleMessage, other]);
    const complete = vi
      .spyOn(api, "loadFullMessage")
      .mockReset()
      .mockRejectedValueOnce("Connection problem")
      .mockResolvedValueOnce({ ...other, bodyText: "All of it", isPartial: false });
    render({ ...reader(), props: { ...reader().props, threaded: true } });
    const button = await screen.findByRole("button", { name: "Download the rest" });
    expect(load).toHaveBeenCalledWith(1, "thr-1-7", 7);
    expect(complete).not.toHaveBeenCalled();
    fireEvent.click(button);
    expect(await screen.findByText(/Connection problem/)).toBeInTheDocument();
    fireEvent.click(await screen.findByRole("button", { name: "Download the rest" }));
    expect(await screen.findByText("All of it")).toBeInTheDocument();
    expect(screen.queryByText(/Connection problem/)).not.toBeInTheDocument();
    expect(complete).toHaveBeenLastCalledWith(8);
  });

  it("lists many links in parts, with suspicious ones first", async () => {
    const links = Array.from(
      { length: 250 },
      (_, i) => `<a href="https://site${i}.example/">Link ${i}</a>`
    ).join("");
    vi.spyOn(api, "getMessageDetail").mockResolvedValueOnce({
      ...sampleMessage,
      bodyHtml: `${links}<a href="https://evil.example/">bank.example</a>`,
    });
    renderReader();
    const shown = () => screen.getAllByTitle(/^Open in system browser/);
    await screen.findByText("bank.example");
    expect(shown()).toHaveLength(100);
    expect(shown()[0]).toHaveTextContent("bank.example");
    fireEvent.click(screen.getByRole("button", { name: "Show more links" }));
    expect(shown()).toHaveLength(200);
  });

  it("reports whether an attachment was saved, declined, or failed", async () => {
    vi.spyOn(api, "getMessageDetail").mockResolvedValueOnce(sampleMessage);
    const save = vi
      .spyOn(api, "saveAttachment")
      .mockRejectedValueOnce("Connection problem")
      .mockResolvedValueOnce(null)
      .mockResolvedValueOnce("/downloads/invoice.exe");

    renderReader();
    fireEvent.click(await screen.findByText("invoice.exe"));
    expect(save).toHaveBeenCalledWith(
      expect.objectContaining({ id: 1, messageId: 7, filename: "invoice.exe" })
    );
    expect(
      await screen.findByText(/Couldn't save invoice.exe: Connection problem/)
    ).toBeInTheDocument();

    fireEvent.click(screen.getByText("invoice.exe"));
    expect(screen.getByText("Saving invoice.exe...")).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.queryByText("Saving invoice.exe...")).not.toBeInTheDocument()
    );
    expect(screen.queryByText(/Saved to|Couldn't save/)).not.toBeInTheDocument();

    fireEvent.click(screen.getByText("invoice.exe"));
    expect(await screen.findByText("Saved to /downloads/invoice.exe")).toBeInTheDocument();
  });
});
