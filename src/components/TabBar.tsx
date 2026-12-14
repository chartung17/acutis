import { Inbox, Mail, PenSquare, X } from "lucide-react";
import type { OpenTab } from "../types/mail";

interface TabBarProps {
  tabs: OpenTab[];
  activeTabId: string;
  onSelectTab: (id: string) => void;
  onCloseTab: (id: string) => void;
}

export function TabBar({
  tabs,
  activeTabId,
  onSelectTab,
  onCloseTab,
}: TabBarProps) {
  return (
    <div className="flex h-9 shrink-0 items-end gap-0.5 overflow-x-auto border-b border-slate-200 bg-slate-100/90 px-2 pt-1 dark:border-slate-800 dark:bg-slate-950">
      <div
        className="mr-1.5 flex h-8 shrink-0 items-center gap-1.5 px-1 select-none"
        title="Acutis Mail"
      >
        <img src="/favicon.svg" alt="Acutis Mail" className="h-5 w-5" />
      </div>
      {tabs.map((tab) => {
        const isActive = tab.id === activeTabId;
        const Icon =
          tab.kind === "inbox"
            ? Inbox
            : tab.kind === "compose"
              ? PenSquare
              : Mail;

        return (
          <div
            key={tab.id}
            onClick={() => onSelectTab(tab.id)}
            role="tab"
            aria-selected={isActive}
            className={`group flex h-8 max-w-[220px] min-w-[110px] cursor-pointer items-center gap-1.5 rounded-t-md border-x border-t px-2.5 text-xs transition-colors select-none ${
              isActive
                ? "border-slate-200 bg-white font-medium text-slate-900 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-100"
                : "border-transparent bg-transparent text-slate-600 hover:bg-slate-200/70 hover:text-slate-900 dark:text-slate-400 dark:hover:bg-slate-800/70 dark:hover:text-slate-200"
            }`}
          >
            <Icon className="h-3.5 w-3.5 shrink-0 opacity-75" />
            <span className="truncate flex-1">{tab.title}</span>
            {tab.kind !== "inbox" && (
              <button
                type="button"
                aria-label={`Close ${tab.title}`}
                onClick={(e) => {
                  e.stopPropagation();
                  onCloseTab(tab.id);
                }}
                className="rounded p-0.5 opacity-60 hover:bg-slate-200 hover:opacity-100 dark:hover:bg-slate-700"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>
        );
      })}
    </div>
  );
}
