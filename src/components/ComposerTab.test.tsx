import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { Account, DraftAttachment, DraftInput } from "../types/mail";
import { ComposerTab } from "./ComposerTab";

const account = {
  id: 1,
  email: "me@example.org",
  displayName: "Me",
  isDemo: false,
} as Account;

const onClose = vi.fn();
let saved: DraftInput[] = [];

function renderComposer(
  props: Partial<React.ComponentProps<typeof ComposerTab>> = {}
) {
  render(
    <ComposerTab
      accounts={[account]}
      initialAccountId={1}
      initialDraftId={null}
      mode="new"
      replyToMessageId={null}
      initialTo="sam@example.com"
      initialCc=""
      initialBcc=""
      initialAttachments={[]}
      forwardFilesFrom={null}
      initialSubject="Hello"
      initialBody=""
      onClose={onClose}
      {...props}
    />
  );
}

const send = () => fireEvent.click(screen.getByRole("button", { name: "Send" }));

describe("ComposerTab", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    onClose.mockReset();
    saved = [];
    vi.spyOn(api, "autocompleteAddresses").mockResolvedValue([]);
    vi.spyOn(api, "saveDraft").mockImplementation(async (input) => {
      saved.push(input);
      return { ...input, id: 7, attachments: [], losesFormatting: false, updatedAt: 0 };
    });
  });

  it("saves the latest text before sending, then closes without saving again", async () => {
    const sendDraft = vi.spyOn(api, "sendDraft").mockResolvedValue("sent");
    renderComposer({ initialBcc: "hidden@example.com" });
    fireEvent.change(screen.getByPlaceholderText("Write your message..."), {
      target: { value: "Last words" },
    });
    send();
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(sendDraft).toHaveBeenCalledExactlyOnceWith(7, false);
    expect(saved.at(-1)).toMatchObject({
      bodyText: "Last words",
      bccAddrs: "hidden@example.com",
    });
    const saves = saved.length;
    await act(() => new Promise((r) => setTimeout(r, 700)));
    expect(saved).toHaveLength(saves);
  });

  it("stays open with the reason when sending fails", async () => {
    vi.spyOn(api, "sendDraft").mockRejectedValue("no such user");
    renderComposer();
    send();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Not sent: no such user"
    );
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  });

  it("does not send when the draft can't be saved", async () => {
    vi.spyOn(api, "saveDraft").mockRejectedValue("disk full");
    const sendDraft = vi.spyOn(api, "sendDraft").mockResolvedValue("sent");
    renderComposer();
    send();
    expect(await screen.findByRole("alert")).toHaveTextContent("Not sent");
    expect(sendDraft).not.toHaveBeenCalled();
  });

  it("uploads and removes files, and reports ones that are refused", async () => {
    const add = vi
      .spyOn(api, "addDraftAttachment")
      .mockResolvedValueOnce([{ id: 3, filename: "a.txt", sizeBytes: 2048 }])
      .mockRejectedValueOnce("too large");
    const remove = vi.spyOn(api, "removeDraftAttachment").mockResolvedValue();
    renderComposer();
    const [a, b] = [new File(["a"], "a.txt"), new File(["b"], "b.bin")];
    fireEvent.change(screen.getByLabelText("Attach files"), {
      target: { files: [a, b] },
    });
    expect(await screen.findByText("a.txt (2 KB)")).toBeInTheDocument();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Couldn't attach b.bin: too large"
    );
    expect(add).toHaveBeenNthCalledWith(1, 7, a);
    fireEvent.click(screen.getByRole("button", { name: "Remove a.txt" }));
    await waitFor(() =>
      expect(screen.queryByText("a.txt (2 KB)")).not.toBeInTheDocument()
    );
    expect(remove).toHaveBeenCalledWith(3);
  });

  it("waits for a removal before sending", async () => {
    let removed: () => void = () => {};
    vi.spyOn(api, "removeDraftAttachment").mockReturnValue(
      new Promise((resolve) => (removed = resolve))
    );
    renderComposer({
      initialDraftId: 7,
      initialAttachments: [{ id: 1, filename: "secret.txt", sizeBytes: 1 }],
    });
    fireEvent.click(screen.getByRole("button", { name: "Remove secret.txt" }));
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    await act(async () => removed());
    expect(screen.queryByText(/secret\.txt/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  });

  it("sends a message that may have been sent only when asked again", async () => {
    const sendDraft = vi
      .spyOn(api, "sendDraft")
      .mockResolvedValueOnce("unknown")
      .mockResolvedValueOnce("sent");
    renderComposer();
    send();
    expect(await screen.findByText(/may already have been sent/)).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Send again" }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(sendDraft.mock.calls).toEqual([
      [7, false],
      [7, true],
    ]);
  });

  it("doesn't forward without the original files unless told to", async () => {
    const attach = vi.spyOn(api, "attachFromMessage").mockRejectedValue("offline");
    renderComposer({ mode: "forward", forwardFilesFrom: 55 });
    expect(await screen.findByText(/files are not attached/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText(/files are not attached/)).toBeInTheDocument();
    expect(attach).toHaveBeenCalledTimes(2);
    fireEvent.click(screen.getByRole("button", { name: "Leave them out" }));
    expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  });

  it("remembers with the draft that the original files are missing", async () => {
    vi.spyOn(api, "attachFromMessage").mockRejectedValue("offline");
    let close: (() => Promise<boolean>) | null = null;
    renderComposer({
      mode: "forward",
      forwardFilesFrom: 55,
      registerCloseGuard: (guard) => (close = guard),
    });
    expect(await screen.findByText(/files are not attached/)).toBeInTheDocument();
    expect(saved.at(-1)?.forwardFilesFrom).toBe(55);
    fireEvent.click(screen.getByRole("button", { name: "Leave them out" }));
    await act(async () => expect(await close!()).toBe(true));
    expect(saved.at(-1)?.forwardFilesFrom).toBeNull();
  });

  it("closes only after file changes are done, and stays open if one fails", async () => {
    let finish: (result: DraftAttachment[]) => void = () => {};
    let fail: (reason: string) => void = () => {};
    vi.spyOn(api, "addDraftAttachment")
      .mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
      .mockReturnValueOnce(new Promise((_, reject) => (fail = reject)));
    let close: (() => Promise<boolean>) | null = null;
    renderComposer({ registerCloseGuard: (guard) => (close = guard) });
    fireEvent.change(screen.getByLabelText("Attach files"), {
      target: { files: [new File(["a"], "a.txt"), new File(["b"], "b.txt")] },
    });
    const closed = vi.fn();
    const closing = close!().then(closed);
    await waitFor(() => expect(api.addDraftAttachment).toHaveBeenCalledTimes(1));
    await act(async () => finish([{ id: 1, filename: "a.txt", sizeBytes: 1 }]));
    expect(closed).not.toHaveBeenCalled();
    await waitFor(() => expect(api.addDraftAttachment).toHaveBeenCalledTimes(2));
    await act(async () => {
      fail("too large");
      await closing;
    });
    expect(closed).toHaveBeenCalledExactlyOnceWith(false);
    await act(async () => expect(await close!()).toBe(true));
  });

  it.each([
    ["the first save", 0],
    ["a retried save", 1],
  ])("waits for a file added during %s while closing", async (_, failures) => {
    let save: () => void = () => {};
    const saveDraft = vi.mocked(api.saveDraft);
    for (let i = 0; i < failures; i++) saveDraft.mockRejectedValueOnce("disk full");
    saveDraft.mockImplementationOnce(
      (input) =>
        new Promise((resolve) => {
          save = () => resolve({ ...input, id: 7, attachments: [], losesFormatting: false, updatedAt: 0 });
        })
    );
    let finish: (result: DraftAttachment[]) => void = () => {};
    vi.spyOn(api, "addDraftAttachment").mockReturnValue(
      new Promise((resolve) => (finish = resolve))
    );
    let close: (() => Promise<boolean>) | null = null;
    renderComposer({ registerCloseGuard: (guard) => (close = guard) });
    const closed = vi.fn();
    const closing = close!().then(closed);
    await waitFor(() => expect(saveDraft).toHaveBeenCalledTimes(failures + 1));
    fireEvent.change(screen.getByLabelText("Attach files"), {
      target: { files: [new File(["a"], "a.txt")] },
    });
    await act(async () => save());
    await waitFor(() => expect(api.addDraftAttachment).toHaveBeenCalled());
    expect(closed).not.toHaveBeenCalled();
    await act(async () => {
      finish([{ id: 1, filename: "a.txt", sizeBytes: 1 }]);
      await closing;
    });
    expect(closed).toHaveBeenCalledExactlyOnceWith(true);
  });

  it("stays open when sending starts while closing", async () => {
    let save: () => void = () => {};
    vi.mocked(api.saveDraft).mockImplementationOnce(
      (input) =>
        new Promise((resolve) => {
          save = () => resolve({ ...input, id: 7, attachments: [], losesFormatting: false, updatedAt: 0 });
        })
    );
    let sent: (outcome: "sent") => void = () => {};
    vi.spyOn(api, "sendDraft").mockReturnValue(
      new Promise((resolve) => (sent = resolve))
    );
    let close: (() => Promise<boolean>) | null = null;
    renderComposer({ registerCloseGuard: (guard) => (close = guard) });
    const closing = close!();
    await waitFor(() => expect(api.saveDraft).toHaveBeenCalled());
    send();
    await act(async () => {
      save();
      expect(await closing).toBe(false);
    });
    await waitFor(() => expect(api.sendDraft).toHaveBeenCalled());
    await act(async () => sent("sent"));
    expect(onClose).toHaveBeenCalled();
  });

  it("closes while sending only if that send is ignored", async () => {
    let sent: (outcome: "sent") => void = () => {};
    vi.spyOn(api, "sendDraft").mockReturnValue(
      new Promise((resolve) => (sent = resolve))
    );
    let close: ((ignoredSends?: number[]) => Promise<boolean>) | null = null;
    renderComposer({ registerCloseGuard: (guard) => (close = guard) });
    send();
    await waitFor(() => expect(api.sendDraft).toHaveBeenCalled());
    const id = vi.mocked(api.sendDraft).mock.calls[0][0];
    expect(await close!()).toBe(false);
    expect(await close!([id + 1])).toBe(false);
    expect(await close!([id])).toBe(true);
    await act(async () => sent("sent"));
  });

  it("waits for a save even if the send after it is ignored", async () => {
    let close: ((ignoredSends?: number[]) => Promise<boolean>) | null = null;
    vi.spyOn(api, "sendDraft").mockRejectedValue("offline");
    renderComposer({ registerCloseGuard: (guard) => (close = guard) });
    send();
    await screen.findByText(/Not sent/);
    const id = vi.mocked(api.sendDraft).mock.calls[0][0];

    let fail: () => void = () => {};
    vi.mocked(api.saveDraft).mockImplementation(
      () => new Promise((_, reject) => (fail = () => reject("disk full")))
    );
    const saves = vi.mocked(api.saveDraft).mock.calls.length;
    fireEvent.change(screen.getByPlaceholderText("Write your message..."), {
      target: { value: "newer text" },
    });
    send();
    await waitFor(() =>
      expect(api.saveDraft).toHaveBeenCalledTimes(saves + 1)
    );
    let closed: boolean | null = null;
    const closing = close!([id]).then((result) => (closed = result));
    await act(async () => {});
    expect(closed).toBe(null);
    vi.mocked(api.saveDraft).mockRejectedValue("disk full");
    await act(async () => {
      fail();
      await closing;
    });
    expect(closed).toBe(false);
  });

  it("carries the original's files along when forwarding", async () => {
    const attach = vi
      .spyOn(api, "attachFromMessage")
      .mockResolvedValue([{ id: 4, filename: "plan.pdf", sizeBytes: 10 }]);
    renderComposer({ mode: "forward", forwardFilesFrom: 55 });
    expect(await screen.findByText("plan.pdf (10 B)")).toBeInTheDocument();
    expect(attach).toHaveBeenCalledExactlyOnceWith(7, 55);
  });

  it("warns that a draft from another app loses its formatting", () => {
    renderComposer({ initialDraftId: 7, losesFormatting: true });
    expect(screen.getByRole("note")).toHaveTextContent("not the formatting");
  });
});
