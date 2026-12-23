import {
  Archive,
  Database,
  FileEdit,
  Inbox,
  Mail,
  Plus,
  Send,
  Settings,
  Star,
  Tag,
  Trash2,
} from "lucide-react";
import type {
  Account,
  AccountSyncStatus,
  ActiveMailbox,
  Folder,
} from "../types/mail";

interface SidebarProps {
  accounts: Account[];
  folders: Folder[];
  activeMailbox: ActiveMailbox;
  syncStatuses: Record<number, AccountSyncStatus>;
  onSelectMailbox: (mailbox: ActiveMailbox) => void;
  onAddAccount: () => void;
  onManageAccount: (accountId: number) => void;
  onRemoveDemoData: () => void;
  onSeedMessages: (count: number) => void;
  isSeeding: boolean;
}

function folderIcon(role: string) {
  switch (role) {
    case "inbox":
      return Inbox;
    case "sent":
      return Send;
    case "drafts":
      return FileEdit;
    case "archive":
      return Archive;
    case "trash":
      return Trash2;
    case "label":
      return Tag;
    default:
      return Mail;
  }
}

const SYNC_LABELS: Record<
  AccountSyncStatus["state"],
  { text: string; dot: string }
> = {
  connecting: { text: "Connecting", dot: "bg-slate-400" },
  syncing: { text: "Syncing", dot: "bg-blue-500 animate-pulse" },
  idle: { text: "Up to date", dot: "bg-emerald-500" },
  offline: { text: "Offline, retrying", dot: "bg-amber-500" },
  authError: { text: "Sign-in needed", dot: "bg-red-500" },
};

function SyncDot({ status }: { status: AccountSyncStatus | undefined }) {
  if (!status) return null;
  const { text, dot } = SYNC_LABELS[status.state];
  const label = status.message ? `${text}: ${status.message}` : text;
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      className={`h-1.5 w-1.5 shrink-0 rounded-full ${dot}`}
    />
  );
}

export function Sidebar({
  accounts,
  folders,
  activeMailbox,
  syncStatuses,
  onSelectMailbox,
  onAddAccount,
  onManageAccount,
  onRemoveDemoData,
  onSeedMessages,
  isSeeding,
}: SidebarProps) {
  const totalInboxUnread = folders
    .filter((f) => f.role === "inbox")
    .reduce((sum, f) => sum + f.unreadCount, 0);

  const isSelected = (
    accountId: number | null,
    folderId: number | null,
    folderRole: string | null
  ) =>
    activeMailbox.accountId === accountId &&
    activeMailbox.folderId === folderId &&
    activeMailbox.folderRole === folderRole;

  return (
    <aside className="flex w-52 shrink-0 flex-col border-r border-slate-200 bg-slate-50/70 select-none dark:border-slate-800 dark:bg-slate-950/70">
      <div className="flex-1 overflow-y-auto px-2 py-2.5 space-y-4">
        {/* Unified Mailboxes */}
        <div>
          <div className="mb-1 px-2 text-[10px] font-semibold tracking-wider text-slate-400 uppercase dark:text-slate-500">
            Unified
          </div>
          <nav className="space-y-0.5">
            <button
              type="button"
              onClick={() =>
                onSelectMailbox({
                  label: "Unified Inbox",
                  accountId: null,
                  folderId: null,
                  folderRole: "inbox",
                })
              }
              className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                isSelected(null, null, "inbox")
                  ? "bg-blue-600/10 font-semibold text-blue-700 dark:bg-blue-500/20 dark:text-blue-300"
                  : "text-slate-700 hover:bg-slate-200/60 dark:text-slate-300 dark:hover:bg-slate-800/70"
              }`}
            >
              <Inbox className="h-3.5 w-3.5 shrink-0" />
              <span className="flex-1 truncate">All Inboxes</span>
              {totalInboxUnread > 0 && (
                <span className="rounded-full bg-blue-600 px-1.5 py-0.2 text-[10px] font-semibold text-white">
                  {totalInboxUnread.toLocaleString()}
                </span>
              )}
            </button>

            <button
              type="button"
              onClick={() =>
                onSelectMailbox({
                  label: "Starred",
                  accountId: null,
                  folderId: null,
                  folderRole: "starred",
                })
              }
              className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                isSelected(null, null, "starred")
                  ? "bg-blue-600/10 font-semibold text-blue-700 dark:bg-blue-500/20 dark:text-blue-300"
                  : "text-slate-700 hover:bg-slate-200/60 dark:text-slate-300 dark:hover:bg-slate-800/70"
              }`}
            >
              <Star className="h-3.5 w-3.5 shrink-0 text-amber-500" />
              <span className="flex-1 truncate">Starred</span>
            </button>

            <button
              type="button"
              onClick={() =>
                onSelectMailbox({
                  label: "All Mail",
                  accountId: null,
                  folderId: null,
                  folderRole: "all",
                })
              }
              className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                isSelected(null, null, "all")
                  ? "bg-blue-600/10 font-semibold text-blue-700 dark:bg-blue-500/20 dark:text-blue-300"
                  : "text-slate-700 hover:bg-slate-200/60 dark:text-slate-300 dark:hover:bg-slate-800/70"
              }`}
            >
              <Mail className="h-3.5 w-3.5 shrink-0" />
              <span className="flex-1 truncate">All Mail</span>
            </button>
          </nav>
        </div>

        {/* Per-Account Folders */}
        {accounts.map((account) => {
          const accFolders = folders.filter((f) => f.accountId === account.id);
          return (
            <div key={account.id}>
              <div
                className="mb-1 flex items-center gap-1.5 px-2 text-[10px] font-semibold tracking-wider text-slate-400 uppercase dark:text-slate-500"
                title={account.email}
              >
                <span className="flex-1 truncate">{account.email}</span>
                {account.isDemo ? (
                  <span className="font-medium normal-case">demo</span>
                ) : (
                  <>
                    <SyncDot status={syncStatuses[account.id]} />
                    <button
                      type="button"
                      aria-label={`Manage ${account.email}`}
                      title="Manage account"
                      onClick={() => onManageAccount(account.id)}
                      className="rounded p-0.5 hover:bg-slate-200 dark:hover:bg-slate-800"
                    >
                      <Settings className="h-3 w-3" />
                    </button>
                  </>
                )}
              </div>
              <nav className="space-y-0.5">
                {accFolders.map((folder) => {
                  const Icon = folderIcon(folder.role);
                  const active =
                    activeMailbox.accountId === account.id &&
                    activeMailbox.folderId === folder.id;
                  return (
                    <button
                      key={folder.id}
                      type="button"
                      onClick={() =>
                        onSelectMailbox({
                          label: `${folder.name} — ${account.email}`,
                          accountId: account.id,
                          folderId: folder.id,
                          folderRole: folder.role,
                        })
                      }
                      className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
                        active
                          ? "bg-blue-600/10 font-semibold text-blue-700 dark:bg-blue-500/20 dark:text-blue-300"
                          : "text-slate-700 hover:bg-slate-200/60 dark:text-slate-300 dark:hover:bg-slate-800/70"
                      }`}
                    >
                      <Icon className="h-3.5 w-3.5 shrink-0 opacity-75" />
                      <span className="flex-1 truncate">{folder.name}</span>
                      {folder.unreadCount > 0 && (
                        <span className="text-[11px] font-semibold text-slate-600 dark:text-slate-400">
                          {folder.unreadCount.toLocaleString()}
                        </span>
                      )}
                    </button>
                  );
                })}
              </nav>
            </div>
          );
        })}

        <button
          type="button"
          onClick={onAddAccount}
          className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-slate-600 hover:bg-slate-200/60 dark:text-slate-300 dark:hover:bg-slate-800/70"
        >
          <Plus className="h-3.5 w-3.5 shrink-0" />
          <span>Add account</span>
        </button>
      </div>

      {/* Benchmark controls only make sense while sample data is loaded */}
      {accounts.some((a) => a.isDemo) && (
      <div className="border-t border-slate-200 p-2.5 dark:border-slate-800">
        <div className="mb-1.5 flex items-center gap-1.5 text-[10px] font-semibold tracking-wider text-slate-400 uppercase dark:text-slate-500">
          <Database className="h-3 w-3" />
          <span>Benchmark Seed</span>
        </div>
        <div className="grid grid-cols-3 gap-1">
          {[1000, 10000, 50000].map((n) => (
            <button
              key={n}
              type="button"
              disabled={isSeeding}
              onClick={() => onSeedMessages(n)}
              className="rounded border border-slate-200 bg-white px-1.5 py-1 text-[11px] font-medium text-slate-700 transition-colors hover:bg-slate-100 disabled:opacity-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
            >
              +{n / 1000}k
            </button>
          ))}
        </div>
        <button
          type="button"
          disabled={isSeeding}
          onClick={onRemoveDemoData}
          className="mt-1.5 w-full rounded px-1.5 py-1 text-[11px] text-slate-500 hover:bg-slate-200/60 disabled:opacity-50 dark:text-slate-400 dark:hover:bg-slate-800"
        >
          Remove sample data
        </button>
      </div>
      )}
    </aside>
  );
}
