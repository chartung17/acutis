import type { RefObject } from "react";
import {
  Columns2,
  Globe,
  Layers,
  Moon,
  PenSquare,
  Search,
  Settings,
  Sun,
  User,
  X,
} from "lucide-react";
import type { Account, ThemeMode } from "../types/mail";

interface TopBarProps {
  searchInputRef: RefObject<HTMLInputElement | null>;
  searchQuery: string;
  onSearchQueryChange: (q: string) => void;
  searchScope: "global" | "account";
  onToggleSearchScope: () => void;
  activeAccount: Account | null;
  threaded: boolean;
  onToggleThreaded: () => void;
  previewPane: boolean;
  onTogglePreviewPane: () => void;
  theme: ThemeMode;
  onToggleTheme: () => void;
  onCompose: () => void;
  onOpenSettings: () => void;
}

export function TopBar({
  searchInputRef,
  searchQuery,
  onSearchQueryChange,
  searchScope,
  onToggleSearchScope,
  activeAccount,
  threaded,
  onToggleThreaded,
  previewPane,
  onTogglePreviewPane,
  theme,
  onToggleTheme,
  onCompose,
  onOpenSettings,
}: TopBarProps) {
  return (
    <header className="flex h-11 shrink-0 items-center gap-2 border-b border-slate-200 bg-white px-3 dark:border-slate-800 dark:bg-slate-900">
      <button
        type="button"
        onClick={onCompose}
        className="flex items-center gap-1.5 rounded-md bg-blue-600 px-2.5 py-1.5 text-xs font-medium text-white shadow-xs transition-colors hover:bg-blue-700 active:bg-blue-800"
        title="Compose new message (c)"
      >
        <PenSquare className="h-3.5 w-3.5" />
        <span>Compose</span>
      </button>

      {/* Unified Search Bar */}
      <div className="relative flex flex-1 max-w-2xl items-center">
        <Search className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-slate-400" />
        <input
          ref={searchInputRef}
          type="text"
          value={searchQuery}
          onChange={(e) => onSearchQueryChange(e.target.value)}
          placeholder='Search mail (fuzzy) — try from:, subject:, has:attachment, is:unread, "exact phrase"  (/)'
          className="h-8 w-full rounded-md border border-slate-200 bg-slate-50 pr-24 pl-8 text-xs text-slate-900 placeholder-slate-400 outline-none transition-colors focus:border-blue-500 focus:bg-white dark:border-slate-700 dark:bg-slate-950 dark:text-slate-100 dark:placeholder-slate-500 dark:focus:border-blue-500"
        />

        <div className="absolute right-1 flex items-center gap-1">
          {searchQuery && (
            <button
              type="button"
              onClick={() => onSearchQueryChange("")}
              className="rounded p-1 text-slate-400 hover:bg-slate-200 hover:text-slate-700 dark:hover:bg-slate-800 dark:hover:text-slate-200"
              title="Clear search (Esc)"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          )}
          <button
            type="button"
            onClick={onToggleSearchScope}
            disabled={!activeAccount}
            title={
              searchScope === "global"
                ? "Searching all accounts (click to scope to active account)"
                : `Searching ${activeAccount?.email ?? "active account"} (click for all accounts)`
            }
            className={`flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium transition-colors ${
              searchScope === "global" || !activeAccount
                ? "bg-slate-200/80 text-slate-700 hover:bg-slate-200 dark:bg-slate-800 dark:text-slate-300"
                : "bg-blue-100 text-blue-700 hover:bg-blue-200 dark:bg-blue-950 dark:text-blue-300"
            } disabled:opacity-50`}
          >
            {searchScope === "global" || !activeAccount ? (
              <>
                <Globe className="h-3 w-3" />
                <span>All</span>
              </>
            ) : (
              <>
                <User className="h-3 w-3" />
                <span className="max-w-[70px] truncate">
                  {activeAccount.email.split("@")[0]}
                </span>
              </>
            )}
          </button>
        </div>
      </div>

      <div className="ml-auto flex items-center gap-1">
        {/* Threaded / Unthreaded Toggle */}
        <button
          type="button"
          onClick={onToggleThreaded}
          title={
            threaded
              ? "Threaded conversation view (click for flat list)"
              : "Unthreaded flat list (click for threaded view)"
          }
          className={`flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs font-medium transition-colors ${
            threaded
              ? "border-blue-500/40 bg-blue-50 text-blue-700 dark:border-blue-500/40 dark:bg-blue-950/60 dark:text-blue-300"
              : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
          }`}
        >
          <Layers className="h-3.5 w-3.5" />
          <span>{threaded ? "Threaded" : "Flat"}</span>
        </button>

        {/* Preview Pane Toggle (Off by default) */}
        <button
          type="button"
          onClick={onTogglePreviewPane}
          title={
            previewPane
              ? "Hide reading preview pane"
              : "Show reading preview pane"
          }
          className={`flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs font-medium transition-colors ${
            previewPane
              ? "border-blue-500/40 bg-blue-50 text-blue-700 dark:border-blue-500/40 dark:bg-blue-950/60 dark:text-blue-300"
              : "border-slate-200 bg-white text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
          }`}
        >
          <Columns2 className="h-3.5 w-3.5" />
          <span>Preview</span>
        </button>

        {/* Global Light/Dark Theme Toggle */}
        <button
          type="button"
          onClick={onToggleTheme}
          title={`Switch to ${theme === "dark" ? "light" : "dark"} mode`}
          className="flex h-7 w-7 items-center justify-center rounded-md border border-slate-200 bg-white text-slate-600 transition-colors hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
        >
          {theme === "dark" ? (
            <Sun className="h-3.5 w-3.5 text-amber-400" />
          ) : (
            <Moon className="h-3.5 w-3.5" />
          )}
        </button>

        <button
          type="button"
          onClick={onOpenSettings}
          title="Settings"
          aria-label="Settings"
          className="flex h-7 w-7 items-center justify-center rounded-md border border-slate-200 bg-white text-slate-600 transition-colors hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
        >
          <Settings className="h-3.5 w-3.5" />
        </button>
      </div>
    </header>
  );
}
