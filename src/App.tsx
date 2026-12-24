import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { AddAccountDialog } from "./components/AddAccountDialog";
import { ComposerTab, type CloseGuard } from "./components/ComposerTab";
import { ManageAccountDialog } from "./components/ManageAccountDialog";
import { MessageList } from "./components/MessageList";
import { MessageReader } from "./components/MessageReader";
import { SettingsDialog } from "./components/SettingsDialog";
import { Sidebar } from "./components/Sidebar";
import { StatusBar } from "./components/StatusBar";
import { TabBar } from "./components/TabBar";
import { TopBar } from "./components/TopBar";
import { UpdateBanner } from "./components/UpdateBanner";
import { Welcome } from "./components/Welcome";
import { api } from "./lib/api";
import { replyRecipients } from "./lib/compose";
import type {
  Account,
  AccountSyncStatus,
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
  UpdateStatus,
} from "./types/mail";

const PAGE_SIZE = 500;
const DEMO_MESSAGE_COUNT = 2_500;

export function App() {
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [accountsLoaded, setAccountsLoaded] = useState(false);
  const [syncStatuses, setSyncStatuses] = useState<
    Record<number, AccountSyncStatus>
  >({});
  const [isAddingAccount, setIsAddingAccount] = useState(false);
  const [isSettingsOpen, setIsSettingsOpen] = useState(false);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatus | null>(null);
  const [dismissedUpdate, setDismissedUpdate] = useState<string | null>(null);
  const [managedAccountId, setManagedAccountId] = useState<number | null>(null);
  const [folders, setFolders] = useState<Folder[]>([]);
  const [activeMailbox, setActiveMailbox] = useState<ActiveMailbox>({
    label: "Unified Inbox",
    accountId: null,
    folderId: null,
    folderRole: "inbox",
  });

  const [items, setItems] = useState<MessageListItem[]>([]);
  const [total, setTotal] = useState(0);
  const [totalIsEstimate, setTotalIsEstimate] = useState(false);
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
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;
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
      // A new array would restart the message list from its first page.
      setAccounts((prev) =>
        JSON.stringify(prev) === JSON.stringify(accs) ? prev : accs
      );
      setAccountsLoaded(true);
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

  const [isDraftView, setIsDraftView] = useState(false);
  const [draftsReloadTick, setDraftsReloadTick] = useState(0);
  const viewGenRef = useRef(0);

  const fetchMessages = useCallback(
    async (appendOffset = 0, limitOverride?: number, expectedGen?: number) => {
      const gen = expectedGen ?? ++viewGenRef.current;
      if (gen !== viewGenRef.current) return;
      setIsLoading(true);
      const effectiveLimit = limitOverride ?? PAGE_SIZE;
      try {
        if (debouncedQuery.length > 0) {
          const res = await api.searchMessages({
            query: debouncedQuery,
            accountId:
              searchScope === "account" ? activeMailbox.accountId : null,
            // Other searches leave these folders out.
            folderId:
              activeMailbox.folderRole === "spam" ||
              activeMailbox.folderRole === "trash"
                ? activeMailbox.folderId
                : null,
            threaded,
            sort,
            limit: effectiveLimit,
          });
          if (gen !== viewGenRef.current) return;
          setIsDraftView(false);
          setItems(res.items);
          setTotal(res.total);
          setTotalIsEstimate(res.totalIsEstimate);
          setQueryMs(res.queryMs);
        } else if (activeMailbox.folderRole === "drafts") {
          const started = performance.now();
          const drafts = await api.listDrafts(activeMailbox.accountId);
          if (gen !== viewGenRef.current) return;
          const accEmailMap = new Map(accounts.map((a) => [a.id, a.email]));
          const mapped: MessageListItem[] = drafts.map((d) => {
            return {
              id: d.id,
              accountId: d.accountId,
              accountEmail: accEmailMap.get(d.accountId) ?? "",
              folderId: activeMailbox.folderId ?? 0,
              threadId: `draft-${d.id}`,
              threadCount: 1,
              fromName: "Draft",
              fromAddr: d.toAddrs || "(No recipients)",
              toAddrs: d.toAddrs,
              subject: d.subject || "(No subject)",
              snippet: d.bodyText.replace(/\n/g, " ").slice(0, 140),
              highlightedSnippet: null,
              date: d.updatedAt,
              sizeBytes: d.bodyText.length,
              isRead: true,
              isStarred: false,
              hasAttachments:
                d.attachments.length > 0,
            };
          });
          setIsDraftView(true);
          setItems(mapped);
          setTotal(mapped.length);
          setTotalIsEstimate(false);
          setQueryMs(Math.round(performance.now() - started));
        } else {
          const res = await api.listMessages({
            accountId: activeMailbox.accountId,
            folderId: activeMailbox.folderId,
            folderRole: activeMailbox.folderRole,
            threaded,
            sort,
            limit: effectiveLimit,
            offset: appendOffset,
          });
          if (gen !== viewGenRef.current) return;
          setIsDraftView(false);
          if (appendOffset > 0) {
            setItems((prev) => [...prev, ...res.items]);
          } else {
            setItems(res.items);
          }
          setTotal(res.total);
          setTotalIsEstimate(res.totalIsEstimate);
          setQueryMs(res.queryMs);
        }
      } catch (err) {
        if (gen === viewGenRef.current) {
          setBackendError(String(err));
        }
      } finally {
        if (gen === viewGenRef.current) {
          setIsLoading(false);
        }
      }
    },
    [debouncedQuery, searchScope, activeMailbox, threaded, sort, accounts]
  );

  useEffect(() => {
    const gen = ++viewGenRef.current;
    fetchMessages(0, undefined, gen);
  }, [fetchMessages]);

  const draftsReloadRef = useRef({
    isDraftsList: false,
    fetchMessages,
  });
  draftsReloadRef.current = {
    isDraftsList:
      activeMailbox.folderRole === "drafts" && debouncedQuery.length === 0,
    fetchMessages,
  };

  useEffect(() => {
    if (draftsReloadTick === 0) return;
    if (draftsReloadRef.current.isDraftsList) {
      draftsReloadRef.current.fetchMessages(0);
    }
  }, [draftsReloadTick]);

  const handleLoadMore = useCallback(() => {
    if (debouncedQuery.length > 0 || isDraftView) return;
    if (items.length < total && !isLoading) {
      fetchMessages(items.length, undefined, viewGenRef.current);
    }
  }, [debouncedQuery, isDraftView, items.length, total, isLoading, fetchMessages]);

  // Background sync: refresh what's on screen when mail changes. Bursts (a first download
  // reports every batch) are coalesced into at most one refresh per second.
  const [syncTick, setSyncTick] = useState(0);
  const accountIdsRef = useRef(new Set<number>());
  accountIdsRef.current = new Set(accounts.map((a) => a.id));
  const refreshFromSyncRef = useRef(() => {});
  refreshFromSyncRef.current = () => {
    setSyncTick((n) => n + 1);
    refreshMetadata();
    fetchMessages(0, Math.max(PAGE_SIZE, items.length));
  };
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    let disposed = false;
    const unlisten: (() => void)[] = [];
    const keep = (pending: Promise<() => void>) => {
      pending
        .then((stop) => (disposed ? stop() : unlisten.push(stop)))
        .catch((err) => setBackendError(String(err)));
    };
    keep(
      api.onMailChanged(() => {
        timer ??= setTimeout(() => {
          timer = null;
          refreshFromSyncRef.current();
        }, 1000);
      })
    );
    keep(
      api.onSyncStatus((status) => {
        setSyncStatuses((prev) => ({ ...prev, [status.accountId]: status }));
        // Reported whenever an account is added or its sign-in changes, even if the dialog was
        // closed by then.
        if (
          status.state === "connecting" ||
          !accountIdsRef.current.has(status.accountId)
        ) {
          refreshMetadata();
        }
      })
    );
    // Statuses reported before the listeners were attached; newer events win.
    api
      .getSyncStatuses()
      .then((statuses) => {
        if (disposed) return;
        setSyncStatuses((prev) => ({
          ...Object.fromEntries(statuses.map((s) => [s.accountId, s])),
          ...prev,
        }));
      })
      .catch((err) => setBackendError(String(err)));
    return () => {
      disposed = true;
      if (timer) clearTimeout(timer);
      unlisten.forEach((stop) => stop());
    };
  }, [refreshMetadata]);

  /** Closes everything that belonged to accounts that no longer exist. */
  const forgetAccounts = useCallback(
    (removed: Set<number>) => {
      setSyncStatuses((prev) =>
        Object.fromEntries(
          Object.entries(prev).filter(([id]) => !removed.has(Number(id)))
        )
      );
      setTabs((prev) =>
        prev.filter((t) => t.kind === "inbox" || !removed.has(t.accountId))
      );
      setActiveTabId("inbox");
      setSelectedId(null);
      setActiveMailbox((prev) =>
        prev.accountId != null && removed.has(prev.accountId)
          ? {
              label: "Unified Inbox",
              accountId: null,
              folderId: null,
              folderRole: "inbox",
            }
          : prev
      );
      refreshMetadata();
    },
    [refreshMetadata]
  );

  const handleRemoveDemoData = useCallback(async () => {
    try {
      await api.removeDemoData();
      forgetAccounts(new Set(accounts.filter((a) => a.isDemo).map((a) => a.id)));
    } catch (err) {
      setBackendError(String(err));
    }
  }, [accounts, forgetAccounts]);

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

  /** Drafts that are being loaded into a new tab. */
  const openingDraftsRef = useRef(new Set<number>());
  const reportRef = useRef(Promise.resolve());
  /**
   * Tells the backend which drafts are open. Reports are sent one by one, so that an older one
   * can't arrive last.
   */
  const reportOpenDrafts = useCallback(() => {
    const report = reportRef.current.then(() => {
      const open = tabsRef.current.flatMap((t) =>
        t.kind === "compose" && t.draftId !== null ? [t.draftId] : []
      );
      return api.setOpenDrafts([...openingDraftsRef.current, ...open]);
    });
    reportRef.current = report.catch((err) => setBackendError(String(err)));
    return report;
  }, []);

  const openMessageInTab = useCallback(
    (item: MessageListItem) => {
      // Dispatch strictly by displayed row type (`isDraftView`), never by mailbox role alone
      if (isDraftView) {
        // Two editors for one draft would overwrite each other's changes.
        const focusOpenEditor = () => {
          const open = tabsRef.current.find(
            (t) => t.kind === "compose" && t.draftId === item.id
          );
          if (open) setActiveTabId(open.id);
          return open !== undefined;
        };
        if (focusOpenEditor() || openingDraftsRef.current.has(item.id)) return;
        // Not just the draft's id: "Save as new draft" can leave a tab that shows another draft.
        const tabId = `compose-draft-${item.id}-${Date.now()}`;
        // From here on, syncing doesn't remove the draft.
        openingDraftsRef.current.add(item.id);
        const giveUp = () => {
          openingDraftsRef.current.delete(item.id);
          reportOpenDrafts();
        };
        // Always load the stored draft: the list can be older, and sending would then include
        // files that the editor doesn't show.
        reportOpenDrafts()
          .then(() => api.listDrafts(item.accountId))
          .then((freshDrafts) => {
            const draft = freshDrafts.find((d) => d.id === item.id);
            if (!draft) {
              setDraftsReloadTick((t) => t + 1);
              giveUp();
              return;
            }
            // Another editor may have saved this draft for the first time meanwhile.
            if (focusOpenEditor()) {
              giveUp();
              return;
            }
            setTabs((prev) => [
              ...prev,
              {
                id: tabId,
                kind: "compose",
                title: draft.subject || "Draft",
                draftId: draft.id,
                accountId: draft.accountId,
                mode: draft.mode,
                replyToMessageId: draft.replyToMessageId,
                initialTo: draft.toAddrs,
                initialCc: draft.ccAddrs,
                initialBcc: draft.bccAddrs,
                initialAttachments: draft.attachments,
                forwardFilesFrom: draft.forwardFilesFrom,
                losesFormatting: draft.losesFormatting,
                initialSubject: draft.subject,
                initialBody: draft.bodyText,
              },
            ]);
            setActiveTabId(tabId);
          })
          .catch((err) => {
            giveUp();
            setBackendError(`Couldn't open the draft: ${err}`);
          });
        return;
      }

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

      // Mark read on open (scoped to active folder/role in threaded mode)
      if (!item.isRead) {
        const gen = viewGenRef.current;
        const markReadPromise = threaded
          ? api.setThreadRead(
              item.accountId,
              item.threadId,
              true,
              debouncedQuery.length > 0 ? null : activeMailbox.folderId,
              debouncedQuery.length > 0 ? null : activeMailbox.folderRole
            )
          : api.setMessagesRead([item.id], true);
        markReadPromise.then(() => {
          // Always refresh global folder unread counts even if the user switched mailboxes
          refreshMetadata();
          if (gen !== viewGenRef.current) return;
          setItems((prev) =>
            prev.map((m) => (m.id === item.id ? { ...m, isRead: true } : m))
          );
          if (items.length < total) {
            fetchMessages(0, Math.max(PAGE_SIZE, items.length), gen);
          }
        });
      }
    },
    [
      isDraftView,
      threaded,
      debouncedQuery,
      activeMailbox.folderId,
      activeMailbox.folderRole,
      refreshMetadata,
      items.length,
      total,
      fetchMessages,
      reportOpenDrafts,
    ]
  );

  const openComposerTab = useCallback(
    (
      mode: "new" | "reply" | "reply_all" | "forward",
      sourceMsg?: MessageDetail
    ) => {
      const defaultAccId =
        sourceMsg?.accountId ?? activeMailbox.accountId ?? accounts[0]?.id ?? 1;
      const tabId = `compose-${Date.now()}`;
      const ownAddresses = accounts.map((a) => a.email);
      const isDemo = accounts.find((a) => a.id === defaultAccId)?.isDemo;
      let initialTo = "";
      let initialCc = "";
      let initialSubject = "";
      let initialBody = "";

      if (sourceMsg) {
        if (mode === "reply") {
          initialTo = replyRecipients(sourceMsg, ownAddresses, false).to;
          initialSubject = sourceMsg.subject.startsWith("Re:")
            ? sourceMsg.subject
            : `Re: ${sourceMsg.subject}`;
          initialBody = `\n\nOn ${new Date(sourceMsg.date * 1000).toLocaleString()}, ${sourceMsg.fromName || sourceMsg.fromAddr} wrote:\n> ${sourceMsg.bodyText.replace(/\n/g, "\n> ")}`;
        } else if (mode === "reply_all") {
          ({ to: initialTo, cc: initialCc } = replyRecipients(
            sourceMsg,
            ownAddresses,
            true
          ));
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
          initialBcc: "",
          initialAttachments: [],
          forwardFilesFrom:
            mode === "forward" && sourceMsg?.hasAttachments && !isDemo
              ? sourceMsg.id
              : null,
          losesFormatting: false,
          initialSubject,
          initialBody,
        },
      ]);
      setActiveTabId(tabId);
    },
    [accounts, activeMailbox.accountId]
  );

  const composeCloseGuardsRef = useRef<Map<string, CloseGuard>>(
    new Map()
  );

  const closeTab = useCallback(async (tabId: string, skipGuard = false) => {
    if (tabId === "inbox") return;
    if (!skipGuard) {
      const guard = composeCloseGuardsRef.current.get(tabId);
      if (guard) {
        const canClose = await guard();
        if (!canClose) {
          // Keep the tab open and focus it so the user sees the save error
          // and can retry saving or explicitly Discard.
          setActiveTabId(tabId);
          return;
        }
      }
    }
    setTabs((prev) => {
      const idx = prev.findIndex((t) => t.id === tabId);
      if (idx === -1) return prev;
      const closing = prev[idx];
      const next = prev.filter((t) => t.id !== tabId);
      const fallback = next[Math.max(0, idx - 1)]?.id ?? "inbox";
      setActiveTabId((curr) => (curr === tabId ? fallback : curr));
      if (closing.kind === "compose") {
        setDraftsReloadTick((t) => t + 1);
      }
      return next;
    });
  }, []);

  const openDrafts = tabs
    .flatMap((t) => (t.kind === "compose" && t.draftId !== null ? [t.draftId] : []))
    .sort((a, b) => a - b)
    .join(",");
  useEffect(() => {
    for (const id of openDrafts.split(",")) openingDraftsRef.current.delete(Number(id));
    reportOpenDrafts();
  }, [openDrafts, reportOpenDrafts]);

  // While the app is closing, nothing can be edited any more.
  const [isLocked, setIsLocked] = useState(false);
  // Quitting and updating can overlap, so each takes back only its own lock.
  const locksRef = useRef(0);
  const focusedRef = useRef<HTMLElement | null>(null);
  const lock = useCallback((on: boolean) => {
    const wasLocked = locksRef.current > 0;
    locksRef.current += on ? 1 : -1;
    if (wasLocked === locksRef.current > 0) return;
    if (on) {
      // Otherwise keys that were just pressed still reach the field.
      focusedRef.current = document.activeElement as HTMLElement | null;
      focusedRef.current?.blur();
    }
    flushSync(() => setIsLocked(on));
    if (!on) focusedRef.current?.focus();
  }, []);

  /** Saves every open draft. Resolves to the tab of one that can't be closed yet, if any. */
  const saveOpenDrafts = useCallback(async (ignoredSends?: number[]) => {
    const results = await Promise.all(
      [...composeCloseGuardsRef.current].map(async ([tabId, guard]) => ({
        tabId,
        saved: await guard(ignoredSends).catch(() => false),
      }))
    );
    return results.find((r) => !r.saved)?.tabId ?? null;
  }, []);

  const installUpdate = useCallback(async () => {
    try {
      await api.downloadUpdate();
    } catch {
      return; // Part of the update status.
    }
    // Nothing may change between saving and restarting.
    lock(true);
    try {
      const unsaved = await saveOpenDrafts();
      if (unsaved !== null) {
        setIsSettingsOpen(false);
        setActiveTabId(unsaved);
        setBackendError(
          "The update is ready. Finish with this message, then update again."
        );
        return;
      }
      await api.installUpdate();
    } catch {
      // Part of the update status.
    } finally {
      lock(false);
    }
  }, [saveOpenDrafts, lock]);

  /** Requests to quit that hold a lock. */
  const quittingRef = useRef(new Set<number>());
  const cancelQuit = useCallback(
    (request: number) => {
      if (quittingRef.current.delete(request)) lock(false);
    },
    [lock]
  );
  const quitRef = useRef<Parameters<typeof api.onQuitRequested>[0]>(() => {});
  quitRef.current = async ({ request, ignoredSends }) => {
    quittingRef.current.add(request);
    lock(true);
    const unsaved = await saveOpenDrafts(ignoredSends);
    // The user may be doing something else by now.
    if (!quittingRef.current.has(request)) return;
    if (unsaved !== null) {
      setIsSettingsOpen(false);
      setActiveTabId(unsaved);
      setBackendError("This message isn't saved yet, so Acutis Mail didn't quit.");
    }
    const isClosing = await api
      .draftsSaved(request, unsaved === null)
      .catch(() => false);
    if (!isClosing) cancelQuit(request);
  };

  const openMailRef = useRef<(messageId: number | null) => void>(() => {});
  openMailRef.current = async (messageId) => {
    const showInbox = () => {
      setSearchQuery("");
      setActiveMailbox({
        label: "Unified Inbox",
        accountId: null,
        folderId: null,
        folderRole: "inbox",
      });
      setTabs((prev) =>
        prev.map((t) =>
          t.id === "inbox" ? { ...t, title: "Unified Inbox" } : t
        )
      );
      setActiveTabId("inbox");
    };
    if (messageId === null) return showInbox();
    try {
      const message = await api.getMessageDetail(messageId);
      const tabId = `msg-${message.id}`;
      setTabs((prev) =>
        prev.some((t) => t.id === tabId)
          ? prev
          : [
              ...prev,
              {
                id: tabId,
                kind: "message",
                title: message.subject || "(No subject)",
                messageId: message.id,
                accountId: message.accountId,
                threadId: message.threadId,
                themeOverride: "inherit",
              },
            ]
      );
      setActiveTabId(tabId);
      if (!message.isRead) {
        await api.setMessagesRead([message.id], true);
        refreshFromSyncRef.current();
      }
    } catch {
      // It was deleted or moved since.
      showInbox();
    }
  };

  useEffect(() => {
    let disposed = false;
    const unlisten: (() => void)[] = [];
    const keep = (pending: Promise<() => void>) => {
      pending
        .then((stop) => (disposed ? stop() : unlisten.push(stop)))
        .catch((err) => setBackendError(String(err)));
    };
    keep(api.onOpenMail((id) => openMailRef.current(id)));
    keep(api.onQuitRequested((quit) => quitRef.current(quit)));
    keep(api.onQuitCancelled(cancelQuit));
    keep(api.onUpdateStatus(setUpdateStatus));
    api
      .getUpdateStatus()
      .then((status) => {
        // An event that came first is newer.
        if (!disposed) setUpdateStatus((prev) => prev ?? status);
      })
      .catch((err) => setBackendError(String(err)));
    return () => {
      disposed = true;
      unlisten.forEach((stop) => stop());
    };
  }, [cancelQuit]);

  const handleToggleRead = useCallback(
    async (
      id: number,
      currentIsRead: boolean,
      threadRef?: { accountId: number; threadId: string }
    ) => {
      if (isDraftView && threadRef) return;
      const gen = viewGenRef.current;
      const next = !currentIsRead;
      if (threaded && threadRef) {
        await api.setThreadRead(
          threadRef.accountId,
          threadRef.threadId,
          next,
          debouncedQuery.length > 0 ? null : activeMailbox.folderId,
          debouncedQuery.length > 0 ? null : activeMailbox.folderRole
        );
      } else {
        await api.setMessagesRead([id], next);
      }
      // Always refresh global folder unread counts even if the user switched mailboxes
      refreshMetadata();
      if (gen !== viewGenRef.current) return;
      setItems((prev) =>
        prev.map((m) => (m.id === id ? { ...m, isRead: next } : m))
      );
      if (items.length < total) {
        await fetchMessages(0, Math.max(PAGE_SIZE, items.length), gen);
      }
    },
    [
      isDraftView,
      threaded,
      debouncedQuery,
      activeMailbox.folderId,
      activeMailbox.folderRole,
      refreshMetadata,
      items.length,
      total,
      fetchMessages,
    ]
  );

  const handleToggleStar = useCallback(
    async (id: number, currentIsStarred: boolean, fromList = false) => {
      if (isDraftView && fromList) return;
      const gen = viewGenRef.current;
      const next = !currentIsStarred;
      await api.setMessagesStarred([id], next);
      if (gen !== viewGenRef.current) return;
      setItems((prev) =>
        prev.map((m) => (m.id === id ? { ...m, isStarred: next } : m))
      );
      if (items.length < total && sort.some((s) => s.column === "isStarred")) {
        await fetchMessages(0, Math.max(PAGE_SIZE, items.length), gen);
      }
    },
    [isDraftView, items.length, total, sort, fetchMessages]
  );

  const handleArchive = useCallback(
    async (id: number, fromList = false) => {
      if (isDraftView && fromList) return;
      const gen = viewGenRef.current;
      const updated = await api.archiveMessages([id]);
      if (updated === 0) return;
      refreshMetadata();
      closeTab(`msg-${id}`);
      if (gen !== viewGenRef.current) return;
      setItems((prev) => prev.filter((m) => m.id !== id));
      setTotal((t) => Math.max(0, t - 1));
      if (selectedId === id) setSelectedId(null);
    },
    [isDraftView, selectedId, closeTab, refreshMetadata]
  );

  const handleDelete = useCallback(
    async (id: number, fromList = false, messageFolderId?: number) => {
      const gen = viewGenRef.current;
      if (isDraftView && fromList) {
        await api.deleteDraft(id);
        const editor = tabsRef.current.find((t) => t.kind === "compose" && t.draftId === id);
        if (editor) closeTab(editor.id, true);
        if (gen !== viewGenRef.current) {
          // Reconcile via state tick so the effect checks *current* mailbox/query state
          // rather than this async handler's potentially stale closure.
          setDraftsReloadTick((t) => t + 1);
          return;
        }
        setItems((prev) => prev.filter((m) => m.id !== id));
        setTotal((t) => Math.max(0, t - 1));
        if (selectedId === id) setSelectedId(null);
        return;
      }
      const fromTrash =
        messageFolderId !== undefined
          ? folders.some((f) => f.id === messageFolderId && f.role === "trash")
          : fromList &&
            debouncedQuery.length === 0 &&
            activeMailbox.folderRole === "trash";
      const updated = await api.deleteMessages([id], fromTrash);
      if (updated === 0) return;
      refreshMetadata();
      closeTab(`msg-${id}`);
      if (gen !== viewGenRef.current) return;
      setItems((prev) => prev.filter((m) => m.id !== id));
      setTotal((t) => Math.max(0, t - 1));
      if (selectedId === id) setSelectedId(null);
    },
    [
      isDraftView,
      folders,
      debouncedQuery,
      activeMailbox.folderRole,
      selectedId,
      closeTab,
      refreshMetadata,
    ]
  );

  const handleSeedMessages = useCallback(
    async (count: number) => {
      setIsSeeding(true);
      try {
        await api.seedMockMessages(count);
        await refreshMetadata();
        await fetchMessages(0);
      } catch (err) {
        setBackendError(String(err));
      } finally {
        setIsSeeding(false);
      }
    },
    [refreshMetadata, fetchMessages]
  );

  // Gmail-style keyboard shortcuts: j/k, Enter, e (archive), # (delete), / (search), c (compose)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (locksRef.current > 0) return;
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
        handleArchive(items[idx].id, true);
      } else if (e.key === "#" && idx >= 0) {
        e.preventDefault();
        handleDelete(items[idx].id, true, items[idx].folderId);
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
  const managedAccount = accounts.find((a) => a.id === managedAccountId) ?? null;
  const showWelcome = accountsLoaded && accounts.length === 0;

  return (
    <div
      inert={isLocked}
      className="flex h-screen w-screen flex-col overflow-hidden bg-white text-slate-900 dark:bg-slate-900 dark:text-slate-100"
    >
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
        onOpenSettings={() => setIsSettingsOpen(true)}
      />

      {updateStatus?.newVersion &&
        updateStatus.newVersion !== dismissedUpdate && (
          <UpdateBanner
            status={updateStatus}
            onInstall={installUpdate}
            onDismiss={() => setDismissedUpdate(updateStatus.newVersion)}
          />
        )}

      {backendError && (
        <div className="border-b border-red-200 bg-red-50 px-3 py-1.5 text-xs text-red-700 dark:border-red-900 dark:bg-red-950/60 dark:text-red-300">
          Backend notice: {backendError}
        </div>
      )}

      {/* Main Workspace */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {activeTab.kind === "inbox" && showWelcome && (
          <Welcome
            isSeeding={isSeeding}
            onAddAccount={() => setIsAddingAccount(true)}
            onLoadDemo={() => handleSeedMessages(DEMO_MESSAGE_COUNT)}
          />
        )}
        {activeTab.kind === "inbox" && !showWelcome && (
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
              syncStatuses={syncStatuses}
              onAddAccount={() => setIsAddingAccount(true)}
              onManageAccount={setManagedAccountId}
              onRemoveDemoData={handleRemoveDemoData}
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
                onToggleRead={(item) =>
                  handleToggleRead(item.id, item.isRead, {
                    accountId: item.accountId,
                    threadId: item.threadId,
                  })
                }
                onToggleStar={(item) =>
                  handleToggleStar(item.id, item.isStarred, true)
                }
                onLoadMore={handleLoadMore}
                hasMore={
                  debouncedQuery.length === 0 &&
                  !isDraftView &&
                  items.length < total
                }
                isLoading={isLoading}
              />

              {/* Toggleable Reading Preview Pane (Off by default) */}
              {previewPane && (
                <div className="flex w-[46%] min-w-[360px] shrink-0 border-l border-slate-200 dark:border-slate-800">
                  {selectedItem && !isDraftView ? (
                    <MessageReader
                      key={`preview-${selectedItem.id}`}
                      messageId={selectedItem.id}
                      accountId={selectedItem.accountId}
                      threadId={selectedItem.threadId}
                      threaded={threaded}
                      refreshKey={syncTick}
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
                      onDelete={(id, folderId) =>
                        handleDelete(id, false, folderId)
                      }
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
            key={activeTab.id}
            messageId={activeTab.messageId}
            accountId={activeTab.accountId}
            threadId={activeTab.threadId}
            threaded={threaded}
            refreshKey={syncTick}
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
            onDelete={(id, folderId) => handleDelete(id, false, folderId)}
          />
        )}

        {tabs
          .filter(
            (t): t is Extract<OpenTab, { kind: "compose" }> =>
              t.kind === "compose"
          )
          .map((tab) => (
            <div
              key={tab.id}
              className={
                activeTab.id === tab.id
                  ? "flex min-w-0 flex-1 overflow-hidden"
                  : "hidden"
              }
            >
              <ComposerTab
                accounts={accounts}
                initialAccountId={tab.accountId}
                initialDraftId={tab.draftId}
                mode={tab.mode}
                replyToMessageId={tab.replyToMessageId}
                initialTo={tab.initialTo}
                initialCc={tab.initialCc}
                initialBcc={tab.initialBcc}
                initialAttachments={tab.initialAttachments}
                forwardFilesFrom={tab.forwardFilesFrom}
                losesFormatting={tab.losesFormatting}
                initialSubject={tab.initialSubject}
                initialBody={tab.initialBody}
                onDraftChange={(patch) =>
                  setTabs((prev) =>
                    prev.map((t) =>
                      t.id === tab.id && t.kind === "compose"
                        ? {
                            ...t,
                            ...patch,
                            title:
                              patch.initialSubject !== undefined
                                ? patch.initialSubject || "New Message"
                                : t.title,
                          }
                        : t
                    )
                  )
                }
                onDraftSaved={(saved) => {
                  setTabs((prev) =>
                    prev.map((t) =>
                      t.id === tab.id && t.kind === "compose"
                        ? { ...t, draftId: saved.id }
                        : t
                    )
                  );
                  setDraftsReloadTick((t) => t + 1);
                }}
                registerCloseGuard={(guard) => {
                  if (guard) {
                    composeCloseGuardsRef.current.set(tab.id, guard);
                  } else {
                    composeCloseGuardsRef.current.delete(tab.id);
                  }
                }}
                onClose={() => {
                  closeTab(tab.id, true);
                  setDraftsReloadTick((t) => t + 1);
                }}
              />
            </div>
          ))}
      </div>

      <StatusBar
        totalShown={total}
        totalIsEstimate={totalIsEstimate}
        queryMs={queryMs}
        isSearchActive={debouncedQuery.length > 0}
        indexStatus={indexStatus}
        isSeeding={isSeeding}
        syncStatuses={syncStatuses}
        onSyncNow={() => {
          api.syncNow().catch((err) => setBackendError(String(err)));
        }}
      />

      {isAddingAccount && (
        <AddAccountDialog
          onClose={() => setIsAddingAccount(false)}
          onAdded={() => {
            setIsAddingAccount(false);
            refreshMetadata();
          }}
        />
      )}
      {isSettingsOpen && (
        <SettingsDialog
          updateStatus={updateStatus}
          onInstallUpdate={installUpdate}
          onClose={() => setIsSettingsOpen(false)}
        />
      )}
      {managedAccount && (
        <ManageAccountDialog
          key={managedAccount.id}
          account={managedAccount}
          status={syncStatuses[managedAccount.id] ?? null}
          onClose={() => setManagedAccountId(null)}
          onRemoved={(id) => {
            setManagedAccountId(null);
            forgetAccounts(new Set([id]));
          }}
        />
      )}
    </div>
  );
}
export default App;
