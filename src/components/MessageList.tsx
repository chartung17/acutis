import { useEffect, useRef } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import {
  ArrowDown,
  ArrowUp,
  Paperclip,
  RotateCcw,
  Star,
} from "lucide-react";
import { formatCompactDate } from "../lib/format";
import { sanitizeSnippetHtml } from "../lib/sanitize";
import type {
  MessageListItem,
  SortColumn,
  SortKey,
} from "../types/mail";

interface MessageListProps {
  items: MessageListItem[];
  total: number;
  selectedId: number | null;
  sort: SortKey[];
  onSortClick: (column: SortColumn, shiftKey: boolean) => void;
  onResetSort: () => void;
  onSelect: (item: MessageListItem) => void;
  onOpenTab: (item: MessageListItem) => void;
  onToggleRead: (item: MessageListItem) => void;
  onToggleStar: (item: MessageListItem) => void;
  onLoadMore: () => void;
  hasMore: boolean;
  isLoading: boolean;
}

const ROW_HEIGHT = 34;

export function MessageList({
  items,
  total,
  selectedId,
  sort,
  onSortClick,
  onResetSort,
  onSelect,
  onOpenTab,
  onToggleRead,
  onToggleStar,
  onLoadMore,
  hasMore,
  isLoading,
}: MessageListProps) {
  const parentRef = useRef<HTMLDivElement | null>(null);

  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 16,
  });

  // Scroll selected message into view when navigating via keyboard (j/k)
  useEffect(() => {
    if (selectedId == null) return;
    const idx = items.findIndex((m) => m.id === selectedId);
    if (idx >= 0) {
      virtualizer.scrollToIndex(idx, { align: "auto" });
    }
  }, [selectedId, items, virtualizer]);

  // Incremental infinite loading for 150k+ mailboxes
  const virtualItems = virtualizer.getVirtualItems();
  useEffect(() => {
    const last = virtualItems[virtualItems.length - 1];
    if (!last) return;
    if (last.index >= items.length - 40 && hasMore && !isLoading) {
      onLoadMore();
    }
  }, [virtualItems, items.length, hasMore, isLoading, onLoadMore]);

  const renderSortIndicator = (column: SortColumn) => {
    const idx = sort.findIndex((s) => s.column === column);
    if (idx === -1) return null;
    const key = sort[idx];
    return (
      <span className="inline-flex items-center gap-0.5 text-blue-600 dark:text-blue-400">
        {key.direction === "asc" ? (
          <ArrowUp className="h-3 w-3" />
        ) : (
          <ArrowDown className="h-3 w-3" />
        )}
        {sort.length > 1 && (
          <span className="text-[9px] font-bold">{idx + 1}</span>
        )}
      </span>
    );
  };

  const headerBtn =
    "flex items-center gap-1 text-[11px] font-medium text-slate-500 hover:text-slate-900 dark:text-slate-400 dark:hover:text-slate-100 select-none";

  return (
    <div className="flex min-w-0 flex-1 flex-col bg-white dark:bg-slate-900">
      {/* Clickable Multi-Column Sort Header */}
      <div className="flex h-7 shrink-0 items-center border-b border-slate-200 bg-slate-50/90 px-2 text-xs dark:border-slate-800 dark:bg-slate-950/60">
        <button
          type="button"
          onClick={(e) => onSortClick("isRead", e.shiftKey)}
          title="Sort by Read/Unread (Shift+Click for multi-column sort)"
          className={`${headerBtn} w-6 justify-center`}
        >
          <span className="h-2 w-2 rounded-full bg-blue-500/70" />
          {renderSortIndicator("isRead")}
        </button>

        <button
          type="button"
          onClick={(e) => onSortClick("isStarred", e.shiftKey)}
          title="Sort by Starred (Shift+Click for multi-column sort)"
          className={`${headerBtn} w-7 justify-center`}
        >
          <Star className="h-3 w-3" />
          {renderSortIndicator("isStarred")}
        </button>

        <button
          type="button"
          onClick={(e) => onSortClick("from", e.shiftKey)}
          title="Sort by Sender (Shift+Click for multi-column sort)"
          className={`${headerBtn} w-44 shrink-0 px-1.5 text-left`}
        >
          <span>From</span>
          {renderSortIndicator("from")}
        </button>

        <button
          type="button"
          onClick={(e) => onSortClick("subject", e.shiftKey)}
          title="Sort by Subject (Shift+Click for multi-column sort)"
          className={`${headerBtn} min-w-0 flex-1 px-1.5 text-left`}
        >
          <span>Subject</span>
          {renderSortIndicator("subject")}
        </button>

        <button
          type="button"
          onClick={(e) => onSortClick("hasAttachments", e.shiftKey)}
          title="Sort by Attachments (Shift+Click for multi-column sort)"
          className={`${headerBtn} w-7 justify-center`}
        >
          <Paperclip className="h-3 w-3" />
          {renderSortIndicator("hasAttachments")}
        </button>

        <button
          type="button"
          onClick={(e) => onSortClick("date", e.shiftKey)}
          title="Sort by Date (Shift+Click for multi-column sort)"
          className={`${headerBtn} w-20 shrink-0 justify-end px-1.5`}
        >
          <span>Date</span>
          {renderSortIndicator("date")}
        </button>

        {sort.length > 0 && (
          <button
            type="button"
            onClick={onResetSort}
            title="Reset to default unread-first sort"
            className="ml-1 rounded p-0.5 text-slate-400 hover:bg-slate-200 hover:text-slate-700 dark:hover:bg-slate-800 dark:hover:text-slate-200"
          >
            <RotateCcw className="h-3 w-3" />
          </button>
        )}
      </div>

      {/* Virtualized 1-Line Message List */}
      <div ref={parentRef} className="flex-1 overflow-y-auto">
        {items.length === 0 && !isLoading ? (
          <div className="flex h-full flex-col items-center justify-center gap-1 text-xs text-slate-400 dark:text-slate-500">
            <span>No messages match this view.</span>
          </div>
        ) : (
          <div
            style={{
              height: `${virtualizer.getTotalSize()}px`,
              width: "100%",
              position: "relative",
            }}
          >
            {virtualItems.map((vRow) => {
              const item = items[vRow.index];
              const isSelected = item.id === selectedId;
              const isUnread = !item.isRead;

              return (
                <div
                  key={item.id}
                  onClick={() => onSelect(item)}
                  onDoubleClick={() => onOpenTab(item)}
                  style={{
                    position: "absolute",
                    top: 0,
                    left: 0,
                    width: "100%",
                    height: `${vRow.size}px`,
                    transform: `translateY(${vRow.start}px)`,
                  }}
                  className={`group flex cursor-pointer items-center border-b border-slate-100 px-2 text-xs transition-colors select-none dark:border-slate-800/70 ${
                    isSelected
                      ? "bg-blue-50/90 dark:bg-blue-950/50"
                      : isUnread
                        ? "bg-white hover:bg-slate-50 dark:bg-slate-900 dark:hover:bg-slate-800/60"
                        : "bg-slate-50/40 hover:bg-slate-100/70 dark:bg-slate-900/50 dark:hover:bg-slate-800/40"
                  }`}
                >
                  {/* One-click Read/Unread Dot */}
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      onToggleRead(item);
                    }}
                    title={isUnread ? "Mark as read" : "Mark as unread"}
                    className="flex h-6 w-6 shrink-0 items-center justify-center rounded hover:bg-slate-200/70 dark:hover:bg-slate-700/70"
                  >
                    <span
                      className={`h-2 w-2 rounded-full transition-colors ${
                        isUnread
                          ? "bg-blue-600 dark:bg-blue-400"
                          : "border border-slate-300 bg-transparent opacity-0 group-hover:opacity-100 dark:border-slate-600"
                      }`}
                    />
                  </button>

                  {/* One-click Star */}
                  <button
                    type="button"
                    onClick={(e) => {
                      e.stopPropagation();
                      onToggleStar(item);
                    }}
                    title={item.isStarred ? "Unstar" : "Star"}
                    className="flex h-6 w-7 shrink-0 items-center justify-center rounded hover:bg-slate-200/70 dark:hover:bg-slate-700/70"
                  >
                    <Star
                      className={`h-3.5 w-3.5 transition-colors ${
                        item.isStarred
                          ? "fill-amber-400 text-amber-400"
                          : "text-slate-300 group-hover:text-slate-400 dark:text-slate-600 dark:group-hover:text-slate-500"
                      }`}
                    />
                  </button>

                  {/* Sender */}
                  <div
                    className={`w-44 shrink-0 truncate px-1.5 ${
                      isUnread
                        ? "font-semibold text-slate-950 dark:text-white"
                        : "font-normal text-slate-700 dark:text-slate-300"
                    }`}
                    title={`${item.fromName} <${item.fromAddr}>`}
                  >
                    {item.fromName || item.fromAddr}
                    {item.threadCount > 1 && (
                      <span className="ml-1.5 inline-flex items-center rounded bg-slate-200/90 px-1 text-[10px] font-medium text-slate-600 dark:bg-slate-800 dark:text-slate-400">
                        {item.threadCount}
                      </span>
                    )}
                  </div>

                  {/* Subject + Optional / Highlighted Snippet */}
                  <div className="flex min-w-0 flex-1 items-baseline gap-1.5 truncate px-1.5">
                    <span
                      className={`shrink-0 max-w-[55%] truncate ${
                        isUnread
                          ? "font-semibold text-slate-950 dark:text-white"
                          : "font-normal text-slate-800 dark:text-slate-200"
                      }`}
                    >
                      {item.subject || "(No subject)"}
                    </span>
                    <span className="text-slate-300 dark:text-slate-700">—</span>
                    {item.highlightedSnippet ? (
                      <span
                        className="search-snippet min-w-0 flex-1 truncate text-slate-500 dark:text-slate-400"
                        dangerouslySetInnerHTML={{
                          __html: sanitizeSnippetHtml(item.highlightedSnippet),
                        }}
                      />
                    ) : (
                      <span className="min-w-0 flex-1 truncate text-slate-500 dark:text-slate-400">
                        {item.snippet}
                      </span>
                    )}
                  </div>

                  {/* Attachment Indicator */}
                  <div className="flex w-7 shrink-0 items-center justify-center">
                    {item.hasAttachments && (
                      <Paperclip className="h-3.5 w-3.5 text-slate-400 dark:text-slate-500" />
                    )}
                  </div>

                  {/* Compact Date */}
                  <div
                    className={`w-20 shrink-0 px-1.5 text-right tabular-nums ${
                      isUnread
                        ? "font-semibold text-slate-900 dark:text-slate-100"
                        : "text-slate-500 dark:text-slate-400"
                    }`}
                  >
                    {formatCompactDate(item.date)}
                  </div>
                </div>
              );
            })}
          </div>
        )}
        {hasMore && (
          <div className="py-2 text-center text-[11px] text-slate-400">
            Loaded {items.length.toLocaleString()} of {total.toLocaleString()}...
          </div>
        )}
      </div>
    </div>
  );
}
