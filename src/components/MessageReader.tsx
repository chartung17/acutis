import { useEffect, useMemo, useState } from "react";
import {
  Archive,
  Forward,
  Image as ImageIcon,
  Mail,
  MailOpen,
  Moon,
  Paperclip,
  Reply,
  ReplyAll,
  Star,
  Sun,
  Trash2,
} from "lucide-react";
import { api } from "../lib/api";
import { formatBytes, formatFullDate } from "../lib/format";
import { buildSanitizedEmailSrcDoc } from "../lib/sanitize";
import type {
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
  onToggleRead: (msg: MessageDetail) => void;
  onToggleStar: (msg: MessageDetail) => void;
  onArchive: (msgId: number) => void;
  onDelete: (msgId: number) => void;
}

function EmailBodyFrame({
  msg,
  effectiveTheme,
}: {
  msg: MessageDetail;
  effectiveTheme: ThemeMode;
}) {
  const [allowImages, setAllowImages] = useState(false);

  // Reset image permission when switching messages
  useEffect(() => {
    setAllowImages(false);
  }, [msg.id]);

  const sanitized = useMemo(() => {
    if (!msg.bodyHtml) return null;
    return buildSanitizedEmailSrcDoc(msg.bodyHtml, allowImages, effectiveTheme);
  }, [msg.bodyHtml, allowImages, effectiveTheme]);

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

  return (
    <div className="flex flex-col">
      {sanitized.blockedImageCount > 0 && !allowImages && (
        <div className="mb-2 flex items-center justify-between rounded-md border border-amber-200 bg-amber-50 px-3 py-1.5 text-xs text-amber-900 dark:border-amber-900/50 dark:bg-amber-950/40 dark:text-amber-200">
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

      <iframe
        title={`Email content ${msg.id}`}
        sandbox="allow-popups allow-popups-to-escape-sandbox"
        srcDoc={sanitized.srcDoc}
        className={`min-h-[340px] w-full rounded-md border ${
          effectiveTheme === "dark"
            ? "border-slate-800 bg-slate-900"
            : "border-slate-200 bg-white"
        }`}
      />
    </div>
  );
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
}: MessageReaderProps) {
  const [messages, setMessages] = useState<MessageDetail[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);

    const load = threaded
      ? api.getThreadMessages(accountId, threadId)
      : api.getMessageDetail(messageId).then((m) => [m]);

    load
      .then((res) => {
        if (!cancelled) {
          setMessages(res);
          setLoading(false);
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

  const effectiveTheme: ThemeMode =
    themeOverride === "inherit" ? globalTheme : themeOverride;

  const primaryMsg = messages[messages.length - 1] ?? null;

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
            onClick={() => onDelete(primaryMsg.id)}
            title="Delete (#)"
            className="rounded p-1.5 text-slate-600 hover:bg-red-100 hover:text-red-600 dark:text-slate-300 dark:hover:bg-red-950/60 dark:hover:text-red-400"
          >
            <Trash2 className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            onClick={() => {
              onToggleRead(primaryMsg);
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
              onToggleStar(primaryMsg);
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

            <EmailBodyFrame msg={msg} effectiveTheme={effectiveTheme} />

            {msg.attachments.length > 0 && (
              <div className="mt-3 flex flex-wrap gap-1.5 border-t border-slate-200/70 pt-2.5 dark:border-slate-800">
                {msg.attachments.map((att) => (
                  <div
                    key={att.id}
                    className="flex items-center gap-1.5 rounded-md border border-slate-200 bg-white px-2.5 py-1 text-[11px] text-slate-700 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300"
                  >
                    <Paperclip className="h-3 w-3 text-slate-400" />
                    <span className="font-medium">{att.filename}</span>
                    <span className="text-slate-400">
                      ({formatBytes(att.sizeBytes)})
                    </span>
                  </div>
                ))}
              </div>
            )}
          </article>
        ))}
      </div>
    </div>
  );
}
