import { useEffect, useRef, useState } from "react";
import {
  Bold,
  Check,
  Italic,
  Link2,
  List,
  Paperclip,
  Send,
  Trash2,
  X,
} from "lucide-react";
import { api } from "../lib/api";
import type {
  Account,
  AddressSuggestion,
  Draft,
  DraftAttachment,
} from "../types/mail";

/**
 * Saves the draft and resolves to whether the tab can close. It can't while the message is being
 * sent, unless its draft is in `ignoredSends`.
 */
export type CloseGuard = (ignoredSends?: number[]) => Promise<boolean>;

interface ComposerTabProps {
  accounts: Account[];
  initialAccountId: number;
  initialDraftId: number | null;
  mode: "new" | "reply" | "reply_all" | "forward";
  replyToMessageId: number | null;
  initialTo: string;
  initialCc: string;
  initialBcc: string;
  initialAttachments: DraftAttachment[];
  forwardFilesFrom: number | null;
  losesFormatting?: boolean;
  initialSubject: string;
  initialBody: string;
  onDraftChange?: (patch: {
    draftId?: number | null;
    accountId?: number;
    initialTo?: string;
    initialCc?: string;
    initialBcc?: string;
    initialSubject?: string;
    initialBody?: string;
  }) => void;
  onDraftSaved?: (draft: Draft) => void;
  registerCloseGuard?: (guard: CloseGuard | null) => void;
  onClose: () => void;
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function Question({
  text,
  primary,
  onPrimary,
  secondary,
  onSecondary,
}: {
  text: string;
  primary: string;
  onPrimary: () => void;
  secondary: string;
  onSecondary: () => void;
}) {
  return (
    <div
      role="alert"
      className="flex items-center gap-2 border-b border-amber-200 bg-amber-50 px-4 py-1.5 text-xs text-amber-900 dark:border-amber-900/50 dark:bg-amber-950/50 dark:text-amber-200"
    >
      <span className="flex-1">{text}</span>
      <button
        type="button"
        onClick={onPrimary}
        className="rounded bg-amber-600 px-2.5 py-0.5 text-[11px] font-medium text-white hover:bg-amber-700"
      >
        {primary}
      </button>
      <button
        type="button"
        onClick={onSecondary}
        className="rounded border border-amber-400 px-2.5 py-0.5 text-[11px] font-medium hover:bg-amber-100 dark:border-amber-700 dark:hover:bg-amber-900/50"
      >
        {secondary}
      </button>
    </div>
  );
}

export function ComposerTab({
  accounts,
  initialAccountId,
  initialDraftId,
  mode,
  replyToMessageId,
  initialTo,
  initialCc,
  initialBcc,
  initialAttachments,
  forwardFilesFrom,
  losesFormatting = false,
  initialSubject,
  initialBody,
  onDraftChange,
  onDraftSaved,
  registerCloseGuard,
  onClose,
}: ComposerTabProps) {
  const [accountId, setAccountId] = useState(initialAccountId);
  const [draftId, setDraftId] = useState<number | null>(initialDraftId);
  const [toAddrs, setToAddrs] = useState(initialTo);
  const [ccAddrs, setCcAddrs] = useState(initialCc);
  const [bccAddrs, setBccAddrs] = useState(initialBcc);
  const [showCcBcc, setShowCcBcc] = useState(
    Boolean(initialCc || initialBcc)
  );
  const [subject, setSubject] = useState(initialSubject);
  const [body, setBody] = useState(initialBody);
  const [attachments, setAttachments] =
    useState<DraftAttachment[]>(initialAttachments);
  const [changingFiles, setChangingFiles] = useState(0);
  // The message whose files must still be attached. Saved with the draft.
  const [filesFrom, setFilesFrom] = useState(forwardFilesFrom);
  // Attaching them failed.
  const [filesMissing, setFilesMissing] = useState(false);
  // The draft was handed to the server, but it's unknown whether it was sent.
  const [mayBeSent, setMayBeSent] = useState(false);
  const [isSending, setIsSending] = useState(false);
  const sendingRef = useRef(false);
  const [suggestions, setSuggestions] = useState<AddressSuggestion[]>([]);
  const [saveState, setSaveState] = useState<
    "idle" | "saving" | "saved" | "not_found" | "error"
  >("idle");
  const saveStateRef = useRef(saveState);
  saveStateRef.current = saveState;
  const [composeError, setComposeError] = useState<string | null>(null);
  const [discardError, setDiscardError] = useState<string | null>(null);
  const [retrySaveTick, setRetrySaveTick] = useState(0);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const saveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const inFlightSaveRef = useRef<Promise<number | null> | null>(null);
  const hasInFlightSaveRef = useRef(false);
  const discardingRef = useRef(false);
  const skippedSaveDuringDiscardRef = useRef(false);
  const isFirstRenderRef = useRef(true);
  const mountedRef = useRef(true);
  const draftIdRef = useRef<number | null>(initialDraftId);
  const saveSeqRef = useRef(0);

  const latestDraftRef = useRef({
    accountId,
    replyToMessageId,
    mode,
    toAddrs,
    ccAddrs,
    bccAddrs,
    subject,
    body,
    filesFrom,
  });
  latestDraftRef.current = {
    accountId,
    replyToMessageId,
    mode,
    toAddrs,
    ccAddrs,
    bccAddrs,
    subject,
    body,
    filesFrom,
  };

  useEffect(() => {
    draftIdRef.current = draftId;
  }, [draftId]);

  const onDraftChangeRef = useRef(onDraftChange);
  onDraftChangeRef.current = onDraftChange;

  const onDraftSavedRef = useRef(onDraftSaved);
  onDraftSavedRef.current = onDraftSaved;

  const registerCloseGuardRef = useRef(registerCloseGuard);
  registerCloseGuardRef.current = registerCloseGuard;

  // Keep parent tab state synced so switching away from this tab never loses edits
  useEffect(() => {
    onDraftChangeRef.current?.({
      draftId,
      accountId,
      initialTo: toAddrs,
      initialCc: ccAddrs,
      initialBcc: bccAddrs,
      initialSubject: subject,
      initialBody: body,
    });
  }, [draftId, accountId, toAddrs, ccAddrs, bccAddrs, subject, body]);

  // Local SQLite address autocomplete on "To" field
  useEffect(() => {
    const lastPart = toAddrs.split(",").pop()?.trim() ?? "";
    if (lastPart.length < 2) {
      setSuggestions([]);
      return;
    }
    const timer = setTimeout(() => {
      api
        .autocompleteAddresses(lastPart, 6)
        .then(setSuggestions)
        .catch(() => setSuggestions([]));
    }, 120);
    return () => clearTimeout(timer);
  }, [toAddrs]);

  const persistCurrentDraft = (overrideId?: number | null) => {
    const seq = ++saveSeqRef.current;
    const snap = latestDraftRef.current;
    hasInFlightSaveRef.current = true;
    const prev = inFlightSaveRef.current ?? Promise.resolve(draftIdRef.current);
    const next = prev.then(async (prevId) => {
      const latestId = prevId ?? draftIdRef.current;
      const targetId = overrideId !== undefined ? overrideId : latestId;
      try {
        if (discardingRef.current) {
          skippedSaveDuringDiscardRef.current = true;
          return latestId;
        }
        const saved = await api.saveDraft({
          id: targetId,
          accountId: snap.accountId,
          replyToMessageId: snap.replyToMessageId,
          mode: snap.mode,
          toAddrs: snap.toAddrs,
          ccAddrs: snap.ccAddrs,
          bccAddrs: snap.bccAddrs,
          subject: snap.subject,
          bodyHtml: snap.body.replace(/\n/g, "<br/>"),
          bodyText: snap.body,
          forwardFilesFrom: snap.filesFrom,
        });
        if (!discardingRef.current) {
          // Always retain the created draft ID even if a newer save is already queued
          draftIdRef.current = saved.id;
          onDraftSavedRef.current?.(saved);
          if (mountedRef.current) {
            setDraftId(saved.id);
            if (seq === saveSeqRef.current && saveTimerRef.current === null) {
              saveStateRef.current = "saved";
              setSaveState("saved");
            }
          }
        }
        return saved.id;
      } catch (err) {
        if (mountedRef.current && !discardingRef.current && seq === saveSeqRef.current) {
          const msg = String(err);
          const nextState = msg.includes("Not found") ? "not_found" : "error";
          saveStateRef.current = nextState;
          setSaveState(nextState);
        }
        return targetId;
      } finally {
        if (seq === saveSeqRef.current) {
          hasInFlightSaveRef.current = false;
        }
      }
    });
    inFlightSaveRef.current = next;
    return next;
  };

  const discardPromiseRef = useRef<Promise<boolean> | null>(null);

  // Flush any pending debounced edit to SQLite when the compose tab is closed/unmounted
  const persistRef = useRef(persistCurrentDraft);
  persistRef.current = persistCurrentDraft;

  const drainPendingSaves = async () => {
    while (
      !discardPromiseRef.current &&
      !discardingRef.current &&
      (saveTimerRef.current !== null ||
        (hasInFlightSaveRef.current && inFlightSaveRef.current))
    ) {
      if (saveTimerRef.current !== null) {
        clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
        await persistRef.current();
      } else if (hasInFlightSaveRef.current && inFlightSaveRef.current) {
        await inFlightSaveRef.current;
      }
    }
  };

  /** Saves the latest edits and returns the draft's id, or `null` if saving failed. */
  const ensureSavedDraft = async (): Promise<number | null> => {
    await drainPendingSaves();
    if (draftIdRef.current === null || saveStateRef.current === "error") {
      await persistRef.current();
    }
    return saveStateRef.current === "error" ||
      saveStateRef.current === "not_found"
      ? null
      : draftIdRef.current;
  };

  useEffect(() => {
    mountedRef.current = true;
    const isSending = (ignoredSends: number[]) =>
      sendingRef.current && !ignoredSends.includes(draftIdRef.current ?? -1);
    const saveBeforeClose = async (ignoredSends: number[]): Promise<boolean> => {
      // An ignored one was saved before it was sent.
      if (sendingRef.current) return !isSending(ignoredSends);
      if (discardPromiseRef.current) {
        return await discardPromiseRef.current;
      }
      if (discardingRef.current) return true;
      await drainPendingSaves();
      if (discardPromiseRef.current) {
        return await discardPromiseRef.current;
      }
      if (discardingRef.current) return true;
      if (saveStateRef.current === "error") {
        // Retry a previously failed save before closing; keep tab open if it still fails
        await persistRef.current();
        await drainPendingSaves();
        if (discardPromiseRef.current) {
          return await discardPromiseRef.current;
        }
        if (discardingRef.current) return true;
      }
      return (
        saveTimerRef.current === null &&
        !hasInFlightSaveRef.current &&
        saveStateRef.current !== "error" &&
        saveStateRef.current !== "not_found"
      );
    };
    const beforeClose: CloseGuard = async (ignoredSends = []) => {
      // Reopening the draft must show every file that will be sent.
      filesFailedRef.current = false;
      let queued;
      let saved;
      do {
        queued = filesQueueRef.current;
        await queued;
        saved = await saveBeforeClose(ignoredSends);
        // Files can be added while this saves.
      } while (queued !== filesQueueRef.current);
      return (
        saved && !filesFailedRef.current && !isSending(ignoredSends)
      );
    };
    registerCloseGuardRef.current?.(beforeClose);
    return () => {
      mountedRef.current = false;
      registerCloseGuardRef.current?.(null);
      if (!discardingRef.current && saveTimerRef.current !== null) {
        clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
        persistRef.current();
      }
    };
  }, []);

  // Debounced auto-save to SQLite drafts table (serialized behind any in-flight save)
  useEffect(() => {
    if (isFirstRenderRef.current) {
      isFirstRenderRef.current = false;
      // Skip unnecessary re-save when opening an already-persisted draft;
      // allow prefilled Reply/Forward compositions (initialDraftId === null) to autosave.
      if (initialDraftId !== null) return;
    }
    if (discardingRef.current || saveState === "not_found") return;
    // Only skip creating a brand-new untouched empty draft; clearing fields on an
    // existing or in-flight draft must persist to the saved row.
    if (
      draftIdRef.current === null &&
      !hasInFlightSaveRef.current &&
      !toAddrs &&
      !ccAddrs &&
      !bccAddrs &&
      !subject &&
      !body
    ) {
      return;
    }
    setSaveState("saving");
    const timer = setTimeout(() => {
      saveTimerRef.current = null;
      if (discardingRef.current) return;
      persistCurrentDraft();
    }, 600);
    saveTimerRef.current = timer;
    return () => {
      clearTimeout(timer);
      if (saveTimerRef.current === timer) {
        saveTimerRef.current = null;
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    accountId,
    replyToMessageId,
    mode,
    toAddrs,
    ccAddrs,
    bccAddrs,
    subject,
    body,
    filesFrom,
    retrySaveTick,
  ]);

  /**
   * Changes the attached files, one change at a time. Send waits until all are done. Resolves to
   * whether it worked.
   */
  const filesQueueRef = useRef<Promise<unknown>>(Promise.resolve());
  const filesFailedRef = useRef(false);
  const changeFiles = (failure: string, change: () => Promise<void>) => {
    setChangingFiles((n) => n + 1);
    const done = filesQueueRef.current.then(async () => {
      try {
        await change();
        return true;
      } catch (err) {
        filesFailedRef.current = true;
        setComposeError(`${failure}: ${String(err)}`);
        return false;
      } finally {
        setChangingFiles((n) => n - 1);
      }
    });
    filesQueueRef.current = done;
    return done;
  };

  const attach = (
    failure: string,
    upload: (draftId: number) => Promise<DraftAttachment[]>
  ) =>
    changeFiles(failure, async () => {
      const id = await ensureSavedDraft();
      if (id === null) throw new Error("the draft could not be saved");
      setAttachments(await upload(id));
    });

  const handleFilesChosen = (files: File[]) => {
    setComposeError(null);
    for (const file of files) {
      void attach(`Couldn't attach ${file.name}`, (id) =>
        api.addDraftAttachment(id, file)
      );
    }
  };

  const handleRemoveAttachment = (id: number) =>
    changeFiles("Couldn't remove the file", async () => {
      await api.removeDraftAttachment(id);
      setAttachments((prev) => prev.filter((a) => a.id !== id));
    });

  const attachOriginalFiles = async (from: number) => {
    setComposeError(null);
    setFilesMissing(false);
    const attached = await attach("Couldn't attach the original files", (id) =>
      api.attachFromMessage(id, from)
    );
    if (attached) setFilesFrom(null);
    else setFilesMissing(true);
  };

  // A forwarded message carries its files along.
  const forwardStartedRef = useRef(false);
  useEffect(() => {
    if (forwardFilesFrom === null || forwardStartedRef.current) return;
    forwardStartedRef.current = true;
    void attachOriginalFiles(forwardFilesFrom);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const handleSend = async (resend = false) => {
    if (sendingRef.current || changingFiles > 0 || filesMissing) return;
    sendingRef.current = true;
    setIsSending(true);
    setComposeError(null);
    setMayBeSent(false);
    try {
      const id = await ensureSavedDraft();
      if (id === null) throw new Error("the draft could not be saved");
      if ((await api.sendDraft(id, resend)) === "unknown") {
        setMayBeSent(true);
        return;
      }
      // The draft is gone, so nothing may save it again.
      discardingRef.current = true;
      onClose();
    } catch (err) {
      setComposeError(`Not sent: ${String(err)}`);
    } finally {
      sendingRef.current = false;
      setIsSending(false);
    }
  };

  const handleSaveAsNewDraft = () => {
    if (attachments.length > 0) {
      // They were deleted together with the draft.
      setAttachments([]);
      setComposeError("Attached files were deleted with the draft. Add them again.");
    }
    draftIdRef.current = null;
    setDraftId(null);
    setSaveState("saving");
    persistCurrentDraft(null);
  };

  const applySuggestion = (s: AddressSuggestion) => {
    const parts = toAddrs.split(",");
    parts[parts.length - 1] = ` ${s.email}`;
    setToAddrs(parts.join(",").replace(/^,\s*/, "").trim() + ", ");
    setSuggestions([]);
  };

  const insertFormat = (prefix: string, suffix = "") => {
    const el = textareaRef.current;
    if (!el) return;
    const start = el.selectionStart;
    const end = el.selectionEnd;
    const selected = body.slice(start, end);
    const next =
      body.slice(0, start) + prefix + selected + suffix + body.slice(end);
    setBody(next);
    setTimeout(() => {
      el.focus();
      el.setSelectionRange(start + prefix.length, end + prefix.length);
    }, 0);
  };

  const handleDiscard = () => {
    if (discardPromiseRef.current) return discardPromiseRef.current;
    const run = (async (): Promise<boolean> => {
      discardingRef.current = true;
      skippedSaveDuringDiscardRef.current = false;
      setDiscardError(null);
      const hadPendingTimer = saveTimerRef.current !== null;
      if (saveTimerRef.current) {
        clearTimeout(saveTimerRef.current);
        saveTimerRef.current = null;
      }
      let idToDelete = draftIdRef.current;
      if (inFlightSaveRef.current) {
        const savedId = await inFlightSaveRef.current;
        if (savedId != null) idToDelete = savedId;
      }
      if (idToDelete != null) {
        try {
          await api.deleteDraft(idToDelete);
        } catch (err) {
          discardingRef.current = false;
          // Retain the saved ID so subsequent edits update the existing draft rather than duplicating
          draftIdRef.current = idToDelete;
          setDraftId(idToDelete);
          setDiscardError(`Failed to delete draft: ${String(err)}`);
          if (hadPendingTimer || skippedSaveDuringDiscardRef.current) {
            skippedSaveDuringDiscardRef.current = false;
            setRetrySaveTick((t) => t + 1);
          }
          return false;
        }
      }
      onClose();
      return true;
    })().finally(() => {
      discardPromiseRef.current = null;
    });
    discardPromiseRef.current = run;
    return run;
  };

  return (
    // Disabled while sending, so edits can't be made that wouldn't be sent.
    <fieldset
      disabled={isSending}
      className="m-0 flex min-w-0 flex-1 flex-col border-0 bg-white p-0 dark:bg-slate-900"
    >
      {/* Composer Header */}
      <div className="flex h-10 shrink-0 items-center justify-between border-b border-slate-200 bg-slate-50/80 px-3 dark:border-slate-800 dark:bg-slate-950/60">
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void handleSend()}
            disabled={isSending || changingFiles > 0 || filesMissing || mayBeSent}
            className="flex items-center gap-1.5 rounded-md bg-blue-600 px-3 py-1 text-xs font-medium text-white hover:bg-blue-700 disabled:opacity-50"
          >
            <Send className="h-3.5 w-3.5" />
            <span>{isSending ? "Sending..." : "Send"}</span>
          </button>

          <button
            type="button"
            onClick={() => fileInputRef.current?.click()}
            className="flex items-center gap-1 rounded px-2 py-1 text-xs text-slate-600 hover:bg-slate-200/80 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            <Paperclip className="h-3.5 w-3.5" />
            <span>Attach</span>
          </button>
          <input
            ref={fileInputRef}
            type="file"
            aria-label="Attach files"
            multiple
            className="hidden"
            onChange={(e) => {
              const files = Array.from(e.target.files ?? []);
              // Lets the same file be chosen again after it is removed.
              e.target.value = "";
              handleFilesChosen(files);
            }}
          />

          <button
            type="button"
            onClick={handleDiscard}
            className="flex items-center gap-1 rounded px-2 py-1 text-xs text-slate-500 hover:bg-red-100 hover:text-red-600 dark:text-slate-400 dark:hover:bg-red-950/60 dark:hover:text-red-400"
          >
            <Trash2 className="h-3.5 w-3.5" />
            <span>Discard</span>
          </button>
        </div>

        <div className="flex items-center gap-2 text-[11px] text-slate-400">
          {saveState === "saving" && <span>Saving draft...</span>}
          {saveState === "saved" && (
            <span className="flex items-center gap-1 text-emerald-600 dark:text-emerald-400">
              <Check className="h-3 w-3" />
              <span>Draft auto-saved</span>
            </span>
          )}
          {saveState === "not_found" && (
            <span className="text-amber-600 dark:text-amber-400">
              Draft not saved (deleted)
            </span>
          )}
          {saveState === "error" && (
            <span className="text-red-500">Draft save failed</span>
          )}
        </div>
      </div>

      {saveState === "not_found" && (
        <div
          role="alert"
          className="flex items-center justify-between gap-2 border-b border-amber-200 bg-amber-50 px-4 py-1.5 text-xs text-amber-900 dark:border-amber-900/50 dark:bg-amber-950/50 dark:text-amber-200"
        >
          <span>
            This draft was deleted elsewhere. Your current edits are still in
            the editor.
          </span>
          <button
            type="button"
            onClick={handleSaveAsNewDraft}
            className="rounded bg-amber-600 px-2.5 py-0.5 text-[11px] font-medium text-white hover:bg-amber-700"
          >
            Save as new draft
          </button>
        </div>
      )}

      {composeError && (
        <div
          role="alert"
          className="border-b border-red-200 bg-red-50 px-4 py-1.5 text-xs text-red-800 dark:border-red-900/50 dark:bg-red-950/50 dark:text-red-200"
        >
          {composeError}
        </div>
      )}

      {losesFormatting && (
        <p
          role="note"
          className="border-b border-amber-200 bg-amber-50 px-4 py-1.5 text-xs text-amber-900 dark:border-amber-900/50 dark:bg-amber-950/50 dark:text-amber-200"
        >
          This draft was formatted in another app. Changing or sending it here
          keeps the text and files, but not the formatting.
        </p>
      )}

      {filesMissing && filesFrom !== null && (
        <Question
          text="The original message's files are not attached."
          primary="Try again"
          onPrimary={() => void attachOriginalFiles(filesFrom)}
          secondary="Leave them out"
          onSecondary={() => {
            setFilesFrom(null);
            setFilesMissing(false);
            setComposeError(null);
          }}
        />
      )}

      {mayBeSent && (
        <Question
          text="This message may already have been sent. Check your Sent folder or ask a recipient before sending it again."
          primary="Send again"
          onPrimary={() => void handleSend(true)}
          secondary="Keep as draft"
          onSecondary={() => setMayBeSent(false)}
        />
      )}

      {discardError && (
        <div
          role="alert"
          className="border-b border-red-200 bg-red-50 px-4 py-1.5 text-xs text-red-800 dark:border-red-900/50 dark:bg-red-950/50 dark:text-red-200"
        >
          {discardError}
        </div>
      )}

      {/* Fields */}
      <div className="border-b border-slate-200 px-4 py-2 space-y-1.5 text-xs dark:border-slate-800">
        <div className="flex items-center gap-2">
          <label className="w-14 shrink-0 text-slate-400">From</label>
          <select
            value={accountId}
            onChange={(e) => setAccountId(Number(e.target.value))}
            className="flex-1 rounded border border-transparent bg-transparent py-1 text-slate-800 outline-none focus:border-slate-300 dark:text-slate-200 dark:focus:border-slate-700"
          >
            {accounts.map((a) => (
              <option key={a.id} value={a.id} className="dark:bg-slate-900">
                {a.displayName} &lt;{a.email}&gt;
              </option>
            ))}
          </select>
          {!showCcBcc && (
            <button
              type="button"
              onClick={() => setShowCcBcc(true)}
              className="text-[11px] text-slate-400 hover:text-slate-700 dark:hover:text-slate-200"
            >
              Cc / Bcc
            </button>
          )}
        </div>

        <div className="relative flex items-center gap-2">
          <label className="w-14 shrink-0 text-slate-400">To</label>
          <input
            type="text"
            value={toAddrs}
            onChange={(e) => setToAddrs(e.target.value)}
            placeholder="Recipients (autocompletes from local mail history)"
            className="flex-1 border-b border-slate-100 bg-transparent py-1 text-slate-900 outline-none focus:border-blue-500 dark:border-slate-800 dark:text-slate-100"
          />
          {suggestions.length > 0 && (
            <div className="absolute top-7 left-16 z-20 w-80 rounded-md border border-slate-200 bg-white py-1 shadow-lg dark:border-slate-700 dark:bg-slate-900">
              {suggestions.map((s) => (
                <button
                  key={s.email}
                  type="button"
                  onClick={() => applySuggestion(s)}
                  className="flex w-full items-center justify-between px-3 py-1.5 text-left text-xs hover:bg-blue-50 dark:hover:bg-slate-800"
                >
                  <span className="truncate font-medium text-slate-800 dark:text-slate-200">
                    {s.name || s.email}
                  </span>
                  <span className="ml-2 truncate text-[11px] text-slate-400">
                    {s.email}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>

        {showCcBcc && (
          <>
            <div className="flex items-center gap-2">
              <label className="w-14 shrink-0 text-slate-400">Cc</label>
              <input
                type="text"
                value={ccAddrs}
                onChange={(e) => setCcAddrs(e.target.value)}
                className="flex-1 border-b border-slate-100 bg-transparent py-1 text-slate-900 outline-none focus:border-blue-500 dark:border-slate-800 dark:text-slate-100"
              />
            </div>
            <div className="flex items-center gap-2">
              <label className="w-14 shrink-0 text-slate-400">Bcc</label>
              <input
                type="text"
                value={bccAddrs}
                onChange={(e) => setBccAddrs(e.target.value)}
                className="flex-1 border-b border-slate-100 bg-transparent py-1 text-slate-900 outline-none focus:border-blue-500 dark:border-slate-800 dark:text-slate-100"
              />
            </div>
          </>
        )}

        <div className="flex items-center gap-2">
          <label className="w-14 shrink-0 text-slate-400">Subject</label>
          <input
            type="text"
            value={subject}
            onChange={(e) => setSubject(e.target.value)}
            placeholder="Subject"
            className="flex-1 bg-transparent py-1 font-medium text-slate-900 outline-none dark:text-slate-100"
          />
        </div>
      </div>

      {/* Basic Formatting Bar */}
      <div className="flex items-center gap-1 border-b border-slate-100 px-4 py-1 dark:border-slate-800">
        <button
          type="button"
          onClick={() => insertFormat("**", "**")}
          title="Bold"
          className="rounded p-1 text-slate-500 hover:bg-slate-100 dark:text-slate-400 dark:hover:bg-slate-800"
        >
          <Bold className="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          onClick={() => insertFormat("_", "_")}
          title="Italic"
          className="rounded p-1 text-slate-500 hover:bg-slate-100 dark:text-slate-400 dark:hover:bg-slate-800"
        >
          <Italic className="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          onClick={() => insertFormat("\n- ")}
          title="Bullet list"
          className="rounded p-1 text-slate-500 hover:bg-slate-100 dark:text-slate-400 dark:hover:bg-slate-800"
        >
          <List className="h-3.5 w-3.5" />
        </button>
        <button
          type="button"
          onClick={() => insertFormat("[", "](https://)")}
          title="Insert link"
          className="rounded p-1 text-slate-500 hover:bg-slate-100 dark:text-slate-400 dark:hover:bg-slate-800"
        >
          <Link2 className="h-3.5 w-3.5" />
        </button>

        {(attachments.length > 0 || changingFiles > 0) && (
          <div className="ml-3 flex flex-wrap gap-1">
            {attachments.map((file) => (
              <span
                key={file.id}
                className="inline-flex items-center gap-1 rounded bg-slate-100 px-2 py-0.5 text-[11px] text-slate-600 dark:bg-slate-800 dark:text-slate-300"
              >
                <Paperclip className="h-3 w-3" />
                {file.filename} ({formatSize(file.sizeBytes)})
                <button
                  type="button"
                  aria-label={`Remove ${file.filename}`}
                  onClick={() => void handleRemoveAttachment(file.id)}
                  className="rounded hover:bg-slate-200 dark:hover:bg-slate-700"
                >
                  <X className="h-3 w-3" />
                </button>
              </span>
            ))}
            {changingFiles > 0 && (
              <span className="text-[11px] text-slate-400">Updating files...</span>
            )}
          </div>
        )}
      </div>

      {/* Body Editor */}
      <textarea
        ref={textareaRef}
        value={body}
        onChange={(e) => setBody(e.target.value)}
        placeholder="Write your message..."
        className="flex-1 resize-none bg-transparent p-4 text-[13.5px] leading-relaxed text-slate-900 outline-none dark:text-slate-100"
      />
    </fieldset>
  );
}
