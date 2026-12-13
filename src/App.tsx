import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ComposerTab } from "./components/ComposerTab";
import { MessageList } from "./components/MessageList";
import { MessageReader } from "./components/MessageReader";
import { Sidebar } from "./components/Sidebar";
import { StatusBar } from "./components/StatusBar";
import { TabBar } from "./components/TabBar";
import { TopBar } from "./components/TopBar";
import { api } from "./lib/api";
import type {
  Account,
  ActiveMailbox,
  Folder,
  IndexStatus,
  MessageDetail,
  MessageListItem,
  OpenTab,
  SortColumn,
  SortKey,
  TabThemeOverride,
  ThemeMode,
} from "./types/mail";

const PAGE_SIZE = 500;

export function App() {
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [folders, setFolders] = useState<Folder[]>([]);
  const [activeMailbox, setActiveMailbox] = useState<ActiveMailbox>({
    label: "Unified Inbox",
    accountId: null,
    folderId: null,
    folderRole: "inbox",
  });

  const [items, setItems] = useState<MessageListItem[]>([]);
  const [total, setTotal] = useState(0);
  const [queryMs, setQueryMs] = useState(0);
  const [isLoading, setIsLoading] = useState(false);
  const [selectedId, setSelectedId] = useState<number | null>(null);

  const [searchQuery, setSearchQuery] = useState("");
  const [debouncedQuery, setDebouncedQuery] = useState("");
  const [searchScope, setSearchScope] = useState<"global" | "account">("global");
  const [threaded, setThreaded] = useState(true);
  const [previewPane, setPreviewPane] = useState(false); // Off by default
  const [previewThemeOverride, setPreviewThemeOverride] =
    useState<TabThemeOverride>("inherit");
  const [sort, setSort] = useState<SortKey[]>([]);

  const [theme, setTheme] = useState<ThemeMode>(() => {
    const saved = localStorage.getItem("acutis-theme");
    return saved === "dark" ? "dark" : "light";
  });

  const [tabs, setTabs] = useState<OpenTab[]>([
    { id: "inbox", kind: "inbox", title: "Inbox" },
  ]);
  const [activeTabId, setActiveTabId] = useState<string>("inbox");

  const [indexStatus, setIndexStatus] = useState<IndexStatus | null>(null);
  const [isSeeding, setIsSeeding] = useState(false);
  const [backendError, setBackendError] = useState<string | null>(null);

  const searchInputRef = useRef<HTMLInputElement | null>(null);

  // Sync dark mode class on <html>
  useEffect(() => {
    document.documentElement.classList.toggle("dark", theme === "dark");
    localStorage.setItem("acutis-theme", theme);
  }, [theme]);

  // Debounce search input for instant, jank-free Tantivy queries
  useEffect(() => {
    const timer = setTimeout(() => {
      setDebouncedQuery(searchQuery.trim());
    }, 120);
    return () => clearTimeout(timer);
  }, [searchQuery]);

  const refreshMetadata = useCallback(async () => {
    try {
      const [accs, flds, status] = await Promise.all([
        api.listAccounts(),
        api.listFolders(null),
        api.getIndexStatus(),
      ]);
      setAccounts(accs);
      setFolders(flds);
      setIndexStatus(status);
      setBackendError(null);
    } catch (err) {
      setBackendError(String(err));
    }
  }, []);

  useEffect(() => {
    refreshMetadata();
  }, [refreshMetadata]);

  // Poll index status while background Tantivy worker is catching up
  useEffect(() => {
    const intervalMs = (indexStatus?.pendingIndex ?? 0) > 0 ? 1200 : 8000;
    const id = setInterval(() => {
      api
        .getIndexStatus()
        .then(setIndexStatus)
        .catch(() => {});
    }, intervalMs);
    return () => clearInterval(id);
  }, [indexStatus?.pendingIndex]);

  const activeAccount = useMemo(() => {
    if (activeMailbox.accountId == null) return null;
    return accounts.find((a) => a.id === activeMailbox.accountId) ?? null;
  }, [accounts, activeMailbox.accountId]);

  const fetchMessages = useCallback(
    async (appendOffset = 0) => {
      setIsLoading(true);
      try {
        if (debouncedQuery.length > 0) {
          const res = await api.searchMessages({
            query: debouncedQuery,
            accountId:
              searchScope === "account" ? activeMailbox.accountId : null,
            folderId: null,
            threaded,
            sort,
            limit: PAGE_SIZE,
          });
          setItems(res.items);
          setTotal(res.total);
          setQueryMs(res.queryMs);
        } else {
          const res = await api.listMessages({
            accountId: activeMailbox.accountId,
            folderId: activeMailbox.folderId,
            folderRole: activeMailbox.folderRole,
            threaded,
            sort,
            limit: PAGE_SIZE,
            offset: appendOffset,
          });
          if (appendOffset > 0) {
            setItems((prev) => [...prev, ...res.items]);
          } else {
            setItems(res.items);
          }
          setTotal(res.total);
          setQueryMs(res.queryMs);
        }
      } catch (err) {
        setBackendError(String(err));
      } finally {
        setIsLoading(false);
      }
    },
    [debouncedQuery, searchScope, activeMailbox, threaded, sort]
  );

  useEffect(() => {
    fetchMessages(0);
  }, [fetchMessages]);

  const handleLoadMore = useCallback(() => {
    if (debouncedQuery.length > 0) return;
    if (items.length < total && !isLoading) {
      fetchMessages(items.length);
    }
  }, [debouncedQuery, items.length, total, isLoading, fetchMessages]);

  const handleSortClick = (column: SortColumn, shiftKey: boolean) => {
    setSort((prev) => {
      const existingIdx = prev.findIndex((s) => s.column === column);
      if (shiftKey) {
        if (existingIdx >= 0) {
          const next = [...prev];
          next[existingIdx] = {
            column,
            direction: next[existingIdx].direction === "asc" ? "desc" : "asc",
          };
          return next;
        }
        return [...prev, { column, direction: column === "date" ? "desc" : "asc" }];
      }
      if (existingIdx === 0 && prev.length === 1) {
        return [
          {
            column,
            direction: prev[0].direction === "asc" ? "desc" : "asc",
          },
        ];
      }
      return [{ column, direction: column === "date" ? "desc" : "asc" }];
    });
  };

  const openMessageInTab = useCallback(
    (item: MessageListItem) => {
      const tabId = `msg-${item.id}`;
      setTabs((prev) => {
        if (prev.some((t) => t.id === tabId)) return prev;
        return [
          ...prev,
          {
            id: tabId,
            kind: "message",
            title: item.subject || "(No subject)",
            messageId: item.id,
            accountId: item.accountId,
            threadId: item.threadId,
            themeOverride: "inherit",
          },
        ];
      });
      setActiveTabId(tabId);

      // Mark read on open
      if (!item.isRead) {
        api.setMessagesRead([item.id], true).then(() => {
          setItems((prev) =>
            prev.map((m) => (m.id === item.id ? { ...m, isRead: true } : m))
          );
          refreshMetadata();
        });
      }
    },
    [refreshMetadata]
  );

  const openComposerTab = useCallback(
    (
      mode: "new" | "reply" | "reply_all" | "forward",
      sourceMsg?: MessageDetail
    ) => {
      const defaultAccId =
        sourceMsg?.accountId ?? activeMailbox.accountId ?? accounts[0]?.id ?? 1;
      const tabId = `compose-${Date.now()}`;
      let initialTo = "";
      let initialCc = "";
      let initialSubject = "";
      let initialBody = "";

      if (sourceMsg) {
        if (mode === "reply") {
          initialTo = sourceMsg.fromAddr;
          initialSubject = sourceMsg.subject.startsWith("Re:")
            ? sourceMsg.subject
            : `Re: ${sourceMsg.subject}`;
          initialBody = `\n\nOn ${new Date(sourceMsg.date * 1000).toLocaleString()}, ${sourceMsg.fromName || sourceMsg.fromAddr} wrote:\n> ${sourceMsg.bodyText.replace(/\n/g, "\n> ")}`;
        } else if (mode === "reply_all") {
          initialTo = sourceMsg.fromAddr;
          initialCc = sourceMsg.ccAddrs;
          initialSubject = sourceMsg.subject.startsWith("Re:")
            ? sourceMsg.subject
            : `Re: ${sourceMsg.subject}`;
          initialBody = `\n\nOn ${new Date(sourceMsg.date * 1000).toLocaleString()}, ${sourceMsg.fromName || sourceMsg.fromAddr} wrote:\n> ${sourceMsg.bodyText.replace(/\n/g, "\n> ")}`;
        } else if (mode === "forward") {
          initialSubject = sourceMsg.subject.startsWith("Fwd:")
            ? sourceMsg.subject
            : `Fwd: ${sourceMsg.subject}`;
          initialBody = `\n\n---------- Forwarded message ---------\nFrom: ${sourceMsg.fromName} <${sourceMsg.fromAddr}>\nSubject: ${sourceMsg.subject}\n\n${sourceMsg.bodyText}`;
        }
      }

      setTabs((prev) => [
        ...prev,
        {
          id: tabId,
          kind: "compose",
          title: initialSubject || "New Message",
          draftId: null,
          accountId: defaultAccId,
          mode,
          replyToMessageId: sourceMsg?.id ?? null,
          initialTo,
          initialCc,
          initialSubject,
          initialBody,
        },
      ]);
      setActiveTabId(tabId);
    },
    [accounts, activeMailbox.accountId]
  );

  const closeTab = useCallback(
    (tabId: string) => {
      if (tabId === "inbox") return;
      setTabs((prev) => {
        const idx = prev.findIndex((t) => t.id === tabId);
        const next = prev.filter((t) => t.id !== tabId);
        if (activeTabId === tabId) {
          const fallback = next[Math.max(0, idx - 1)]?.id ?? "inbox";
          setActiveTabId(fallback);
        }
        return next;
      });
    },
    [activeTabId]
  );

  const handleToggleRead = useCallback(
    async (id: number, currentIsRead: boolean) => {
      const next = !currentIsRead;
      await api.setMessagesRead([id], next);
      setItems((prev) =>
        prev.map((m) => (m.id === id ? { ...m, isRead: next } : m))
      );
      refreshMetadata();
    },
    [refreshMetadata]
  );

  const handleToggleStar = useCallback(
    async (id: number, currentIsStarred: boolean) => {
      const next = !currentIsStarred;
      await api.setMessagesStarred([id], next);
      setItems((prev) =>
        prev.map((m) => (m.id === id ? { ...m, isStarred: next } : m))
      );
    },
    []
  );

  const handleArchive = useCallback(
    async (id: number) => {
      await api.archiveMessages([id]);
      setItems((prev) => prev.filter((m) => m.id !== id));
      setTotal((t) => Math.max(0, t - 1));
      if (selectedId === id) setSelectedId(null);
      if (activeTabId === `msg-${id}`) closeTab(`msg-${id}`);
      refreshMetadata();
    },
    [selectedId, activeTabId, closeTab, refreshMetadata]
  );

  const handleDelete = useCallback(
    async (id: number) => {
      await api.deleteMessages([id]);
      setItems((prev) => prev.filter((m) => m.id !== id));
      setTotal((t) => Math.max(0, t - 1));
      if (selectedId === id) setSelectedId(null);
      if (activeTabId === `msg-${id}`) closeTab(`msg-${id}`);
      refreshMetadata();
    },
    [selectedId, activeTabId, closeTab, refreshMetadata]
  );

  const handleSeedMessages = useCallback(
    async (count: number) => {
      setIsSeeding(true);
      try {
        await api.seedMockMessages(count);
        await refreshMetadata();
        await fetchMessages(0);
      } finally {
        setIsSeeding(false);
      }
    },
    [refreshMetadata, fetchMessages]
  );

  // Gmail-style keyboard shortcuts: j/k, Enter, e (archive), # (delete), / (search), c (compose)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const isTyping =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable);

      if (e.key === "Escape") {
        if (document.activeElement === searchInputRef.current) {
          if (searchQuery) {
            setSearchQuery("");
          } else {
            searchInputRef.current?.blur();
          }
        }
        return;
      }

      if (isTyping || e.metaKey || e.ctrlKey || e.altKey) return;

      if (e.key === "/") {
        e.preventDefault();
        setActiveTabId("inbox");
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
        return;
      }

      if (e.key === "c") {
        e.preventDefault();
        openComposerTab("new");
        return;
      }

      if (activeTabId !== "inbox") return;

      const idx = items.findIndex((m) => m.id === selectedId);

      if (e.key === "j") {
        e.preventDefault();
        const nextIdx = Math.min(items.length - 1, idx + 1);
        if (items[nextIdx]) setSelectedId(items[nextIdx].id);
      } else if (e.key === "k") {
        e.preventDefault();
        const prevIdx = Math.max(0, idx <= 0 ? 0 : idx - 1);
        if (items[prevIdx]) setSelectedId(items[prevIdx].id);
      } else if (e.key === "Enter" && idx >= 0) {
        e.preventDefault();
        openMessageInTab(items[idx]);
      } else if (e.key === "e" && idx >= 0) {
        e.preventDefault();
        handleArchive(items[idx].id);
      } else if (e.key === "#" && idx >= 0) {
        e.preventDefault();
        handleDelete(items[idx].id);
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    activeTabId,
    items,
    selectedId,
    searchQuery,
    openMessageInTab,
    openComposerTab,
    handleArchive,
    handleDelete,
  ]);

  const activeTab = tabs.find((t) => t.id === activeTabId) ?? tabs[0];
  const selectedItem = items.find((m) => m.id === selectedId) ?? null;

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-white text-slate-900 dark:bg-slate-900 dark:text-slate-100">
      <TabBar
        tabs={tabs}
        activeTabId={activeTabId}
        onSelectTab={setActiveTabId}
        onCloseTab={closeTab}
      />

      <TopBar
        searchInputRef={searchInputRef}
        searchQuery={searchQuery}
        onSearchQueryChange={(q) => {
          setSearchQuery(q);
          if (activeTabId !== "inbox") setActiveTabId("inbox");
        }}
        searchScope={searchScope}
        onToggleSearchScope={() =>
          setSearchScope((s) => (s === "global" ? "account" : "global"))
        }
        activeAccount={activeAccount}
        threaded={threaded}
        onToggleThreaded={() => setThreaded((t) => !t)}
        previewPane={previewPane}
        onTogglePreviewPane={() => setPreviewPane((p) => !p)}
        theme={theme}
        onToggleTheme={() => setTheme((t) => (t === "dark" ? "light" : "dark"))}
        onCompose={() => openComposerTab("new")}
      />

      {backendError && (
        <div className="border-b border-red-200 bg-red-50 px-3 py-1.5 text-xs text-red-700 dark:border-red-900 dark:bg-red-950/60 dark:text-red-300">
          Backend notice: {backendError}
        </div>
      )}

      {/* Main Workspace */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {activeTab.kind === "inbox" && (
          <>
            <Sidebar
              accounts={accounts}
              folders={folders}
              activeMailbox={activeMailbox}
              onSelectMailbox={(mb) => {
                setActiveMailbox(mb);
                setSearchQuery("");
                setSelectedId(null);
                setTabs((prev) =>
                  prev.map((t) =>
                    t.id === "inbox" ? { ...t, title: mb.label } : t
                  )
                );
              }}
              onSeedMessages={handleSeedMessages}
              isSeeding={isSeeding}
            />

            <div className="flex min-w-0 flex-1 overflow-hidden">
              <MessageList
                items={items}
                total={total}
                selectedId={selectedId}
                sort={sort}
                onSortClick={handleSortClick}
                onResetSort={() => setSort([])}
                onSelect={(item) => setSelectedId(item.id)}
                onOpenTab={openMessageInTab}
                onToggleRead={(item) => handleToggleRead(item.id, item.isRead)}
                onToggleStar={(item) =>
                  handleToggleStar(item.id, item.isStarred)
                }
                onLoadMore={handleLoadMore}
                hasMore={debouncedQuery.length === 0 && items.length < total}
                isLoading={isLoading}
              />

              {/* Toggleable Reading Preview Pane (Off by default) */}
              {previewPane && (
                <div className="flex w-[46%] min-w-[360px] shrink-0 border-l border-slate-200 dark:border-slate-800">
                  {selectedItem ? (
                    <MessageReader
                      messageId={selectedItem.id}
                      accountId={selectedItem.accountId}
                      threadId={selectedItem.threadId}
                      threaded={threaded}
                      globalTheme={theme}
                      themeOverride={previewThemeOverride}
                      onChangeThemeOverride={setPreviewThemeOverride}
                      onReply={(msg, mode) => openComposerTab(mode, msg)}
                      onToggleRead={(msg) =>
                        handleToggleRead(msg.id, msg.isRead)
                      }
                      onToggleStar={(msg) =>
                        handleToggleStar(msg.id, msg.isStarred)
                      }
                      onArchive={handleArchive}
                      onDelete={handleDelete}
                    />
                  ) : (
                    <div className="flex flex-1 items-center justify-center bg-slate-50/40 text-xs text-slate-400 dark:bg-slate-950/40 dark:text-slate-500">
                      Select an email to preview, or double-click to open in a
                      tab.
                    </div>
                  )}
                </div>
              )}
            </div>
          </>
        )}

        {activeTab.kind === "message" && (
          <MessageReader
            messageId={activeTab.messageId}
            accountId={activeTab.accountId}
            threadId={activeTab.threadId}
            threaded={threaded}
            globalTheme={theme}
            themeOverride={activeTab.themeOverride}
            onChangeThemeOverride={(override) =>
              setTabs((prev) =>
                prev.map((t) =>
                  t.id === activeTab.id && t.kind === "message"
                    ? { ...t, themeOverride: override }
                    : t
                )
              )
            }
            onReply={(msg, mode) => openComposerTab(mode, msg)}
            onToggleRead={(msg) => handleToggleRead(msg.id, msg.isRead)}
            onToggleStar={(msg) => handleToggleStar(msg.id, msg.isStarred)}
            onArchive={handleArchive}
            onDelete={handleDelete}
          />
        )}

        {activeTab.kind === "compose" && (
          <ComposerTab
            accounts={accounts}
            initialAccountId={activeTab.accountId}
            initialDraftId={activeTab.draftId}
            mode={activeTab.mode}
            replyToMessageId={activeTab.replyToMessageId}
            initialTo={activeTab.initialTo}
            initialCc={activeTab.initialCc}
            initialSubject={activeTab.initialSubject}
            initialBody={activeTab.initialBody}
            onClose={() => closeTab(activeTab.id)}
          />
        )}
      </div>

      <StatusBar
        totalShown={total}
        queryMs={queryMs}
        isSearchActive={debouncedQuery.length > 0}
        indexStatus={indexStatus}
        isSeeding={isSeeding}
      />
    </div>
  );
}
export default App;
