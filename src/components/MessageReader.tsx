import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Archive,
  ExternalLink,
  Forward,
  Image as ImageIcon,
  Mail,
  MailOpen,
  Moon,
  Paperclip,
  Reply,
  ReplyAll,
  ShieldAlert,
  Star,
  Sun,
  Trash2,
} from "lucide-react";
import { api } from "../lib/api";
import { formatBytes, formatFullDate } from "../lib/format";
import {
  buildSanitizedEmailSrcDoc,
  type ExtractedLink,
} from "../lib/sanitize";
import type {
  AttachmentInfo,
  MessageDetail,
  TabThemeOverride,
  ThemeMode,
} from "../types/mail";

interface MessageReaderProps {
  messageId: number;
  accountId: number;
  threadId: string;
  threaded: boolean;
  globalTheme: ThemeMode;
  themeOverride: TabThemeOverride;
  onChangeThemeOverride: (override: TabThemeOverride) => void;
  onReply: (msg: MessageDetail, mode: "reply" | "reply_all" | "forward") => void;
  /** Flag changes are saved when these settle. */
  onToggleRead: (msg: MessageDetail) => void | Promise<void>;
  onToggleStar: (msg: MessageDetail) => void | Promise<void>;
  onArchive: (msgId: number) => void;
  onDelete: (msgId: number, folderId: number) => void;
  /** Changes whenever synced mail may have changed. */
  refreshKey?: number;
}

/** Links listed at once: mail can contain any number of them. */
const LINKS_SHOWN = 100;
/** The most messages the backend returns of one conversation. */
const THREAD_LIMIT = 100;

function shorten(url: string): string {
  return url.length > 1000 ? `${url.slice(0, 1000)}…` : url;
}

function EmailBodyFrame({
  msg,
  effectiveTheme,
}: {
  msg: MessageDetail;
  effectiveTheme: ThemeMode;
}) {
  const [allowImages, setAllowImages] = useState(false);
  const [pendingSpoofedLink, setPendingSpoofedLink] =
    useState<ExtractedLink | null>(null);
  const [hoveredHref, setHoveredHref] = useState<string | null>(null);
  const [linkLimit, setLinkLimit] = useState(LINKS_SHOWN);
  const [linkError, setLinkError] = useState<string | null>(null);

  const sanitized = useMemo(() => {
    if (!msg.bodyHtml) return null;
    return buildSanitizedEmailSrcDoc(msg.bodyHtml, allowImages, effectiveTheme);
  }, [msg.bodyHtml, allowImages, effectiveTheme]);

  const handleOpenLink = async (link: ExtractedLink, confirmed = false) => {
    if (link.isSpoofed && !confirmed) {
      setPendingSpoofedLink(link);
      return;
    }
    setPendingSpoofedLink(null);
    setLinkError(null);
    try {
      await api.openExternalUrl(link.href);
    } catch (err) {
      setLinkError(String(err));
    }
  };

  if (!sanitized) {
    return (
      <div
        className={`whitespace-pre-wrap rounded-md p-4 font-sans text-[13.5px] leading-relaxed ${
          effectiveTheme === "dark"
            ? "bg-slate-900 text-slate-200"
            : "bg-white text-slate-800"
        }`}
      >
        {msg.bodyText}
      </div>
    );
  }

  const spoofedLinks = sanitized.links.filter((l) => l.isSpoofed);
  const shownLinks = [
    ...spoofedLinks,
    ...sanitized.links.filter((l) => !l.isSpoofed),
  ].slice(0, linkLimit);

  return (
    <div className="flex flex-col gap-2">
      {spoofedLinks.length > 0 && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-md border border-red-300 bg-red-50 px-3 py-2 text-xs text-red-900 dark:border-red-900/60 dark:bg-red-950/50 dark:text-red-200"
        >
          <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0 text-red-600 dark:text-red-400" />
          <div>
            <span className="font-semibold">
              Potential phishing link detected:
            </span>{" "}
            {spoofedLinks.length}{" "}
            {spoofedLinks.length === 1 ? "link displays" : "links display"} a
            different domain than the actual destination URL.
          </div>
        </div>
      )}

      {sanitized.blockedImageCount > 0 && !allowImages && (
        <div className="flex items-center justify-between rounded-md border border-amber-200 bg-amber-50 px-3 py-1.5 text-xs text-amber-900 dark:border-amber-900/50 dark:bg-amber-950/40 dark:text-amber-200">
          <div className="flex items-center gap-2">
            <ImageIcon className="h-3.5 w-3.5 shrink-0" />
            <span>
              Blocked {sanitized.blockedImageCount} remote{" "}
              {sanitized.blockedImageCount === 1 ? "image" : "images"} to
              protect your privacy.
            </span>
          </div>
          <button
            type="button"
            onClick={() => setAllowImages(true)}
            className="rounded bg-amber-600 px-2.5 py-0.5 text-[11px] font-medium text-white hover:bg-amber-700"
          >
            Load images
          </button>
        </div>
      )}

      {/* Strictly sandboxed iframe: no scripts, no same-origin, no popups */}
      <iframe
        title={`Email content ${msg.id}`}
        sandbox=""
        srcDoc={sanitized.srcDoc}
        className={`min-h-[340px] w-full rounded-md border ${
          effectiveTheme === "dark"
            ? "border-slate-800 bg-slate-900"
            : "border-slate-200 bg-white"
        }`}
      />

      {/* Safe external links bar — opens strictly in system browser via validated Rust command */}
      {sanitized.links.length > 0 && (
        <div className="rounded-md border border-slate-200 bg-slate-50/70 p-2 text-xs dark:border-slate-800 dark:bg-slate-950/50">
          <div className="mb-1.5 flex items-center justify-between text-[11px] text-slate-500 dark:text-slate-400">
            <span className="font-medium">
              Links in email ({sanitized.links.length}) — opens in system
              browser
            </span>
            {hoveredHref && (
              <span className="max-w-[60%] truncate font-mono text-[10px] text-slate-600 dark:text-slate-300">
                {shorten(hoveredHref)}
              </span>
            )}
          </div>
          <div className="flex flex-wrap gap-1.5">
            {shownLinks.map((link) => {
              const showLabel =
                Boolean(link.text) &&
                link.text !== link.host &&
                link.text !== link.href;
              return (
                <button
                  key={link.href}
                  type="button"
                  title={`Open in system browser: ${shorten(link.href)}`}
                  onMouseEnter={() => setHoveredHref(link.href)}
                  onMouseLeave={() => setHoveredHref(null)}
                  onClick={() => handleOpenLink(link)}
                  className={`inline-flex max-w-xs items-center gap-1 rounded border px-2 py-0.5 text-[11px] transition-colors ${
                    link.isSpoofed
                      ? "border-red-300 bg-red-50 text-red-800 hover:bg-red-100 dark:border-red-800 dark:bg-red-950/60 dark:text-red-200"
                      : "border-slate-200 bg-white text-blue-700 hover:bg-blue-50 dark:border-slate-700 dark:bg-slate-900 dark:text-blue-300 dark:hover:bg-slate-800"
                  }`}
                >
                  {link.isSpoofed ? (
                    <AlertTriangle className="h-3 w-3 shrink-0 text-red-600 dark:text-red-400" />
                  ) : (
                    <ExternalLink className="h-3 w-3 shrink-0 opacity-70" />
                  )}
                  {showLabel ? (
                    <>
                      <span className="truncate font-medium">{link.text}</span>
                      <span className="shrink-0 opacity-65">({link.host})</span>
                    </>
                  ) : (
                    <span className="truncate">
                      {link.host || shorten(link.href)}
                    </span>
                  )}
                </button>
              );
            })}
            {shownLinks.length < sanitized.links.length && (
              <button
                type="button"
                onClick={() => setLinkLimit((n) => n + LINKS_SHOWN)}
                className="px-2 py-0.5 text-[11px] text-blue-700 hover:underline dark:text-blue-300"
              >
                Show more links
              </button>
            )}
          </div>

          {pendingSpoofedLink && (
            <div className="mt-2 flex flex-wrap items-center justify-between gap-2 rounded border border-red-300 bg-red-50 px-2.5 py-1.5 text-[11px] text-red-900 dark:border-red-800 dark:bg-red-950/60 dark:text-red-200">
              <span>
                Link text claims{" "}
                <strong>{pendingSpoofedLink.claimedHost}</strong>, but points to{" "}
                <strong className="font-mono break-all">
                  {shorten(pendingSpoofedLink.href)}
                </strong>
                . Open anyway?
              </span>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  onClick={() => setPendingSpoofedLink(null)}
                  className="rounded border border-slate-300 bg-white px-2 py-0.5 text-slate-700 hover:bg-slate-100 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
                >
                  Cancel
                </button>
                <button
                  type="button"
                  onClick={() => handleOpenLink(pendingSpoofedLink, true)}
                  className="rounded bg-red-600 px-2 py-0.5 font-medium text-white hover:bg-red-700"
                >
                  Open in browser
                </button>
              </div>
            </div>
          )}

          {linkError && (
            <div className="mt-1.5 text-[11px] text-red-600 dark:text-red-400">
              {linkError}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** New content for a message on screen, keeping flags the user may just have changed. */
function withContentOf(current: MessageDetail, next: MessageDetail) {
  return { ...next, isRead: current.isRead, isStarred: current.isStarred };
}

export function MessageReader({
  messageId,
  accountId,
  threadId,
  threaded,
  globalTheme,
  themeOverride,
  onChangeThemeOverride,
  onReply,
  onToggleRead,
  onToggleStar,
  onArchive,
  onDelete,
  refreshKey = 0,
}: MessageReaderProps) {
  const [messages, setMessages] = useState<MessageDetail[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [completingIds, setCompletingIds] = useState<Set<number>>(new Set());
  const [notice, setNotice] = useState<{
    /** The message whose download this is about. */
    downloadId?: number;
    text: string;
    isError: boolean;
  } | null>(null);

  const saveAttachment = async (att: AttachmentInfo) => {
    setNotice({ text: `Saving ${att.filename}...`, isError: false });
    try {
      const path = await api.saveAttachment(att);
      setNotice(path === null ? null : { text: `Saved to ${path}`, isError: false });
    } catch (err) {
      setNotice({
        text: `Couldn't save ${att.filename}: ${String(err)}`,
        isError: true,
      });
    }
  };

  // Messages whose remainder has been requested, so a refresh doesn't ask again.
  const requestedRef = useRef(new Set<number>());
  // Flag changes being saved, and a count of all starts and finishes. Together they recognize
  // data that may have been read before a change was saved.
  const pendingFlagsRef = useRef(0);
  const flagChangesRef = useRef(0);
  const saveFlag = (saved: void | Promise<void>) => {
    flagChangesRef.current += 1;
    pendingFlagsRef.current += 1;
    void Promise.resolve(saved).finally(() => {
      flagChangesRef.current += 1;
      pendingFlagsRef.current -= 1;
    });
  };
  const refreshKeyRef = useRef(refreshKey);
  refreshKeyRef.current = refreshKey;
  // The refresh that the messages on screen already include.
  const shownKeyRef = useRef(refreshKey);
  const completeOpenedRef = useRef<(loaded: MessageDetail[]) => void>(() => {});
  /** Downloads the rest of a message, also if that failed before. */
  const completeRef = useRef<(id: number) => void>(() => {});

  useEffect(() => {
    let cancelled = false;
    requestedRef.current = new Set();
    shownKeyRef.current = refreshKeyRef.current;
    setLoading(true);
    setError(null);
    setNotice(null);
    setCompletingIds(new Set());

    const complete = (id: number) => {
      if (requestedRef.current.has(id)) return;
      requestedRef.current.add(id);
      setCompletingIds((prev) => new Set([...prev, id]));
      api
        .loadFullMessage(id)
        .then((full) => {
          if (cancelled) return;
          setNotice((prev) => (prev?.downloadId === id ? null : prev));
          setMessages((prev) =>
            prev.map((m) => (m.id === full.id ? withContentOf(m, full) : m))
          );
        })
        .catch((err) => {
          if (cancelled) return;
          setNotice({
            downloadId: id,
            text: `Couldn't download the rest of this message: ${String(err)}`,
            isError: true,
          });
        })
        .finally(() => {
          if (cancelled) return;
          setCompletingIds((prev) => {
            const next = new Set(prev);
            next.delete(id);
            return next;
          });
        });
    };
    completeRef.current = (id) => {
      requestedRef.current.delete(id);
      complete(id);
    };

    // Large messages are synced from their first part. Get the rest of the one that was opened;
    // others in the conversation, which anyone can add to, only when asked.
    const completeOpened = (loaded: MessageDetail[]) => {
      if (loaded.some((m) => m.id === messageId && m.isPartial)) {
        complete(messageId);
      }
    };
    completeOpenedRef.current = completeOpened;

    const load = threaded
      ? api.getThreadMessages(accountId, threadId, messageId)
      : api.getMessageDetail(messageId).then((m) => [m]);

    load
      .then((res) => {
        if (!cancelled) {
          setMessages(res);
          setLoading(false);
          completeOpened(res);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(String(err));
          setLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [messageId, accountId, threadId, threaded]);

  // Pick up new replies and changes made elsewhere, without disturbing what is on screen.
  useEffect(() => {
    // A refresh during the first load waits for it, as its result could be older.
    if (loading || error || refreshKey === shownKeyRef.current) return;
    let cancelled = false;
    const flagChanges = flagChangesRef.current;
    const load = threaded
      ? api.getThreadMessages(accountId, threadId, messageId)
      : api.getMessageDetail(messageId).then((m) => [m]);
    load
      .then((latest) => {
        // A message deleted elsewhere stays readable until the reader is closed.
        if (cancelled) return;
        shownKeyRef.current = refreshKey;
        if (latest.length === 0) return;
        const flagsSaved =
          pendingFlagsRef.current === 0 && flagChanges === flagChangesRef.current;
        setMessages((prev) =>
          latest.map((next) => {
            const current = prev.find((m) => m.id === next.id);
            if (!current) return next;
            if (next.isPartial && !current.isPartial) return current;
            return flagsSaved ? next : withContentOf(current, next);
          })
        );
        completeOpenedRef.current(latest);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [refreshKey, loading, error, messageId, accountId, threadId, threaded]);

  const effectiveTheme: ThemeMode =
    themeOverride === "inherit" ? globalTheme : themeOverride;

  const primaryMsg =
    messages.find((m) => m.id === messageId) ??
    messages[messages.length - 1] ??
    null;

  const cycleThemeOverride = () => {
    if (themeOverride === "inherit") {
      onChangeThemeOverride(globalTheme === "dark" ? "light" : "dark");
    } else if (themeOverride === "light") {
      onChangeThemeOverride("dark");
    } else {
      onChangeThemeOverride("inherit");
    }
  };

  if (loading) {
    return (
      <div className="flex flex-1 items-center justify-center bg-white text-xs text-slate-400 dark:bg-slate-900">
        Loading message...
      </div>
    );
  }

  if (error || !primaryMsg) {
    return (
      <div className="flex flex-1 items-center justify-center bg-white text-xs text-red-500 dark:bg-slate-900">
        {error ?? "Message not found"}
      </div>
    );
  }

  return (
    <div className="flex min-w-0 flex-1 flex-col bg-white dark:bg-slate-900">
      {/* Reader Action Toolbar */}
      <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-slate-200 bg-slate-50/80 px-3 dark:border-slate-800 dark:bg-slate-950/60">
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => onReply(primaryMsg, "reply")}
            className="flex items-center gap-1 rounded px-2 py-1 text-xs font-medium text-slate-700 hover:bg-slate-200/80 dark:text-slate-200 dark:hover:bg-slate-800"
          >
            <Reply className="h-3.5 w-3.5" />
            <span>Reply</span>
          </button>
          <button
            type="button"
            onClick={() => onReply(primaryMsg, "reply_all")}
            className="flex items-center gap-1 rounded px-2 py-1 text-xs font-medium text-slate-700 hover:bg-slate-200/80 dark:text-slate-200 dark:hover:bg-slate-800"
          >
            <ReplyAll className="h-3.5 w-3.5" />
            <span>Reply All</span>
          </button>
          <button
            type="button"
            onClick={() => onReply(primaryMsg, "forward")}
            className="flex items-center gap-1 rounded px-2 py-1 text-xs font-medium text-slate-700 hover:bg-slate-200/80 dark:text-slate-200 dark:hover:bg-slate-800"
          >
            <Forward className="h-3.5 w-3.5" />
            <span>Forward</span>
          </button>

          <span className="mx-1 h-4 w-px bg-slate-200 dark:bg-slate-700" />

          <button
            type="button"
            onClick={() => onArchive(primaryMsg.id)}
            title="Archive (e)"
            className="rounded p-1.5 text-slate-600 hover:bg-slate-200/80 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            <Archive className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            onClick={() => onDelete(primaryMsg.id, primaryMsg.folderId)}
            title="Delete (#)"
            className="rounded p-1.5 text-slate-600 hover:bg-red-100 hover:text-red-600 dark:text-slate-300 dark:hover:bg-red-950/60 dark:hover:text-red-400"
          >
            <Trash2 className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            onClick={() => {
              saveFlag(onToggleRead(primaryMsg));
              setMessages((prev) =>
                prev.map((m) =>
                  m.id === primaryMsg.id ? { ...m, isRead: !m.isRead } : m
                )
              );
            }}
            title={primaryMsg.isRead ? "Mark unread" : "Mark read"}
            className="rounded p-1.5 text-slate-600 hover:bg-slate-200/80 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            {primaryMsg.isRead ? (
              <Mail className="h-3.5 w-3.5" />
            ) : (
              <MailOpen className="h-3.5 w-3.5" />
            )}
          </button>
          <button
            type="button"
            onClick={() => {
              saveFlag(onToggleStar(primaryMsg));
              setMessages((prev) =>
                prev.map((m) =>
                  m.id === primaryMsg.id ? { ...m, isStarred: !m.isStarred } : m
                )
              );
            }}
            title={primaryMsg.isStarred ? "Unstar" : "Star"}
            className="rounded p-1.5 text-slate-600 hover:bg-slate-200/80 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            <Star
              className={`h-3.5 w-3.5 ${
                primaryMsg.isStarred ? "fill-amber-400 text-amber-400" : ""
              }`}
            />
          </button>
        </div>

        {/* Per-Tab Light/Dark Content Override Toggle */}
        <button
          type="button"
          onClick={cycleThemeOverride}
          title="Per-tab light/dark override for newsletters or receipts that break in dark mode"
          className={`flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] font-medium transition-colors ${
            themeOverride !== "inherit"
              ? "border-amber-400/60 bg-amber-50 text-amber-800 dark:border-amber-500/40 dark:bg-amber-950/50 dark:text-amber-300"
              : "border-slate-200 bg-white text-slate-600 hover:bg-slate-100 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
          }`}
        >
          {effectiveTheme === "dark" ? (
            <Moon className="h-3 w-3" />
          ) : (
            <Sun className="h-3 w-3 text-amber-500" />
          )}
          <span>
            Email:{" "}
            {themeOverride === "inherit"
              ? `Auto (${effectiveTheme})`
              : themeOverride === "light"
                ? "Light"
                : "Dark"}
          </span>
        </button>
      </div>

      {/* Scrollable Thread / Message Body */}
      <div className="flex-1 overflow-y-auto p-4 space-y-4">
        <div className="flex items-baseline justify-between gap-2">
          <h1 className="text-base font-semibold text-slate-900 dark:text-slate-100">
            {primaryMsg.subject || "(No subject)"}
          </h1>
          {messages.length > 1 && (
            <span className="shrink-0 rounded-full bg-slate-100 px-2 py-0.5 text-[11px] font-medium text-slate-600 dark:bg-slate-800 dark:text-slate-300">
              {messages.length} messages in thread
            </span>
          )}
        </div>

        {notice && (
          <div
            role={notice.isError ? "alert" : "status"}
            className={`rounded-md border px-3 py-1.5 text-xs break-all ${
              notice.isError
                ? "border-red-200 bg-red-50 text-red-800 dark:border-red-900/60 dark:bg-red-950/50 dark:text-red-200"
                : "border-slate-200 bg-slate-50 text-slate-700 dark:border-slate-800 dark:bg-slate-950 dark:text-slate-300"
            }`}
          >
            {notice.text}
          </div>
        )}

        {messages.length >= THREAD_LIMIT && (
          <p className="text-[11px] text-slate-500 dark:text-slate-400">
            Only the newest messages of this long conversation are shown.
          </p>
        )}

        {messages.map((msg) => (
          <article
            key={msg.id}
            className="rounded-lg border border-slate-200 bg-slate-50/40 p-3 dark:border-slate-800 dark:bg-slate-950/40"
          >
            <header className="mb-3 flex flex-wrap items-start justify-between gap-2 border-b border-slate-200/70 pb-2.5 text-xs dark:border-slate-800">
              <div className="space-y-0.5">
                <div className="flex items-center gap-1.5">
                  <span className="font-semibold text-slate-900 dark:text-slate-100">
                    {msg.fromName || msg.fromAddr}
                  </span>
                  <span className="text-slate-500 dark:text-slate-400">
                    &lt;{msg.fromAddr}&gt;
                  </span>
                </div>
                <div className="text-[11px] text-slate-500 dark:text-slate-400">
                  To: {msg.toAddrs}
                  {msg.ccAddrs ? ` · Cc: ${msg.ccAddrs}` : ""}
                </div>
              </div>
              <div className="text-[11px] text-slate-500 tabular-nums dark:text-slate-400">
                {formatFullDate(msg.date)}
              </div>
            </header>

            {completingIds.has(msg.id) ? (
              <p className="mb-2 text-[11px] text-slate-500 dark:text-slate-400">
                Downloading the rest of this large message...
              </p>
            ) : (
              msg.isPartial && (
                <p className="mb-2 text-[11px] text-slate-500 dark:text-slate-400">
                  Only the beginning of this large message was downloaded.{" "}
                  <button
                    type="button"
                    onClick={() => completeRef.current(msg.id)}
                    className="text-blue-600 hover:underline dark:text-blue-400"
                  >
                    Download the rest
                  </button>
                </p>
              )
            )}
            <EmailBodyFrame msg={msg} effectiveTheme={effectiveTheme} />

            {msg.attachments.length > 0 && (
              <div className="mt-3 flex flex-wrap gap-1.5 border-t border-slate-200/70 pt-2.5 dark:border-slate-800">
                {msg.attachments.map((att) => (
                  <button
                    key={att.id}
                    type="button"
                    onClick={() => void saveAttachment(att)}
                    title={
                      att.isHighRisk
                        ? "High-risk file type — asks before saving"
                        : `Save ${att.filename} to Downloads`
                    }
                    className={`flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-[11px] transition-colors ${
                      att.isHighRisk
                        ? "border-red-300 bg-red-50 text-red-800 hover:bg-red-100 dark:border-red-800 dark:bg-red-950/50 dark:text-red-200"
                        : "border-slate-200 bg-white text-slate-700 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
                    }`}
                  >
                    {att.isHighRisk ? (
                      <AlertTriangle className="h-3 w-3 text-red-600 dark:text-red-400" />
                    ) : (
                      <Paperclip className="h-3 w-3 text-slate-400" />
                    )}
                    <span className="font-medium">{att.filename}</span>
                    <span className="opacity-70">
                      ({formatBytes(att.sizeBytes)})
                    </span>
                  </button>
                ))}
              </div>
            )}
          </article>
        ))}
      </div>
    </div>
  );
}
