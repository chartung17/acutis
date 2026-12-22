import { CheckCircle2, Loader2, RefreshCw } from "lucide-react";
import type { AccountSyncStatus, IndexStatus } from "../types/mail";

interface StatusBarProps {
  totalShown: number;
  totalIsEstimate?: boolean;
  queryMs: number;
  isSearchActive: boolean;
  indexStatus: IndexStatus | null;
  isSeeding: boolean;
  syncStatuses: Record<number, AccountSyncStatus>;
  onSyncNow: () => void;
}

function syncSummary(statuses: AccountSyncStatus[]): string {
  if (statuses.some((s) => s.state === "authError")) return "Sign-in needed";
  if (statuses.some((s) => s.state === "offline")) return "Offline, retrying";
  const remaining = statuses.reduce((sum, s) => sum + s.remaining, 0);
  if (remaining > 0) return `Downloading ${remaining.toLocaleString()} messages`;
  if (statuses.some((s) => s.state !== "idle")) return "Syncing";
  return "Mail up to date";
}

export function StatusBar({
  totalShown,
  totalIsEstimate = false,
  queryMs,
  isSearchActive,
  indexStatus,
  isSeeding,
  syncStatuses,
  onSyncNow,
}: StatusBarProps) {
  const statuses = Object.values(syncStatuses);
  const isSyncing = statuses.some(
    (s) => s.state === "syncing" || s.state === "connecting"
  );
  const pending = indexStatus?.pendingIndex ?? 0;

  return (
    <footer className="flex h-6 shrink-0 items-center justify-between border-t border-slate-200 bg-slate-50 px-3 text-[11px] text-slate-500 select-none dark:border-slate-800 dark:bg-slate-950 dark:text-slate-400">
      <div className="flex items-center gap-3">
        <span>
          {isSearchActive ? "Search hits" : "Messages"}:{" "}
          <strong
            className="font-medium text-slate-700 dark:text-slate-200"
            title={
              totalIsEstimate
                ? "Lower-bound count from bounded candidate hydration; narrow the query for exact total"
                : undefined
            }
          >
            {totalShown.toLocaleString()}
            {totalIsEstimate ? "+" : ""}
          </strong>
        </span>
        <span className="text-slate-400 dark:text-slate-600">·</span>
        <span>{queryMs} ms</span>
        <span className="hidden sm:inline text-slate-400 dark:text-slate-600">
          ·
        </span>
        <span className="hidden sm:inline text-slate-400 dark:text-slate-500">
          j/k navigate · Enter open · e archive · # delete · / search
        </span>
      </div>

      <div className="flex items-center gap-2">
        {statuses.length > 0 && (
          <button
            type="button"
            onClick={onSyncNow}
            title="Check for new mail now"
            className="flex items-center gap-1 rounded px-1 hover:bg-slate-200 dark:hover:bg-slate-800"
          >
            <RefreshCw
              className={`h-3 w-3 ${isSyncing ? "animate-spin" : ""}`}
            />
            <span>{syncSummary(statuses)}</span>
          </button>
        )}
        {isSeeding ? (
          <span className="flex items-center gap-1 text-blue-600 dark:text-blue-400">
            <Loader2 className="h-3 w-3 animate-spin" />
            <span>Seeding SQLite...</span>
          </span>
        ) : pending > 0 ? (
          <span className="flex items-center gap-1 text-amber-600 dark:text-amber-400">
            <Loader2 className="h-3 w-3 animate-spin" />
            <span>
              Indexing Tantivy: {indexStatus?.indexedMessages.toLocaleString()} /{" "}
              {indexStatus?.totalMessages.toLocaleString()} ({pending.toLocaleString()} pending)
            </span>
          </span>
        ) : indexStatus ? (
          <span className="flex items-center gap-1 text-emerald-600 dark:text-emerald-400">
            <CheckCircle2 className="h-3 w-3" />
            <span>
              Tantivy synced ({indexStatus.indexedMessages.toLocaleString()} docs)
            </span>
          </span>
        ) : null}
      </div>
    </footer>
  );
}
