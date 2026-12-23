export interface Account {
  id: number;
  email: string;
  displayName: string;
  provider: string;
  imapHost: string;
  imapPort: number;
  smtpHost: string;
  smtpPort: number;
  authType: string;
  isEnabled: boolean;
  /** Generated sample data that never connects to a server. */
  isDemo: boolean;
}

export type ConnectionSecurity = "tls" | "starttls";

export interface ServerSettings {
  provider: string;
  imapHost: string;
  imapPort: number;
  imapSecurity: ConnectionSecurity;
  smtpHost: string;
  smtpPort: number;
  smtpSecurity: ConnectionSecurity;
  isKnown: boolean;
  hint: string | null;
}

export interface NewAccount {
  email: string;
  displayName: string;
  provider: string;
  /** Empty means "same as the email address". */
  username: string;
  password: string;
  imapHost: string;
  imapPort: number;
  imapSecurity: ConnectionSecurity;
  smtpHost: string;
  smtpPort: number;
  smtpSecurity: ConnectionSecurity;
}

export type SyncState =
  | "connecting"
  | "syncing"
  | "idle"
  | "offline"
  | "authError";

export interface AccountSyncStatus {
  accountId: number;
  state: SyncState;
  message: string | null;
  lastSyncedAt: number | null;
  remaining: number;
}

export interface Folder {
  id: number;
  accountId: number;
  name: string;
  imapPath: string;
  role: string;
  totalCount: number;
  unreadCount: number;
}

export type SortColumn =
  | "isRead"
  | "isStarred"
  | "from"
  | "subject"
  | "date"
  | "size"
  | "hasAttachments";

export type SortDirection = "asc" | "desc";

export interface SortKey {
  column: SortColumn;
  direction: SortDirection;
}

export interface MessageListQuery {
  accountId: number | null;
  folderId: number | null;
  folderRole: string | null;
  threaded: boolean;
  sort: SortKey[];
  limit: number;
  offset: number;
}

export interface SearchQueryRequest {
  query: string;
  accountId: number | null;
  folderId: number | null;
  threaded: boolean;
  sort: SortKey[];
  limit: number;
}

export interface MessageListItem {
  id: number;
  accountId: number;
  accountEmail: string;
  folderId: number;
  threadId: string;
  threadCount: number;
  fromName: string;
  fromAddr: string;
  toAddrs: string;
  subject: string;
  snippet: string;
  highlightedSnippet: string | null;
  date: number;
  sizeBytes: number;
  isRead: boolean;
  isStarred: boolean;
  hasAttachments: boolean;
}

export interface MessageListPage {
  items: MessageListItem[];
  total: number;
  totalIsEstimate: boolean;
  queryMs: number;
}

export interface AttachmentInfo {
  id: number;
  messageId: number;
  filename: string;
  contentType: string;
  sizeBytes: number;
  isInline: boolean;
  isHighRisk: boolean;
}

export interface MessageDetail {
  id: number;
  accountId: number;
  accountEmail: string;
  folderId: number;
  threadId: string;
  messageIdHeader: string | null;
  fromName: string;
  fromAddr: string;
  toAddrs: string;
  ccAddrs: string;
  subject: string;
  bodyText: string;
  bodyHtml: string | null;
  date: number;
  sizeBytes: number;
  isRead: boolean;
  isStarred: boolean;
  hasAttachments: boolean;
  /** Only the beginning of this large message has been downloaded so far. */
  isPartial: boolean;
  /** Where replies should go, if different from the sender. */
  replyTo: string;
  attachments: AttachmentInfo[];
}

export interface DraftInput {
  id: number | null;
  accountId: number;
  replyToMessageId: number | null;
  mode: "new" | "reply" | "reply_all" | "forward";
  toAddrs: string;
  ccAddrs: string;
  bccAddrs: string;
  subject: string;
  bodyHtml: string;
  bodyText: string;
  forwardFilesFrom: number | null;
}

export interface DraftAttachment {
  id: number;
  filename: string;
  sizeBytes: number;
}

export interface Draft {
  id: number;
  accountId: number;
  replyToMessageId: number | null;
  mode: "new" | "reply" | "reply_all" | "forward";
  toAddrs: string;
  ccAddrs: string;
  bccAddrs: string;
  subject: string;
  bodyHtml: string;
  bodyText: string;
  attachments: DraftAttachment[];
  /** The message whose files must still be attached to this forward. */
  forwardFilesFrom: number | null;
  /** Written in another app with formatting that is lost when it's changed or sent here. */
  losesFormatting: boolean;
  updatedAt: number;
}

export interface IndexStatus {
  totalMessages: number;
  pendingIndex: number;
  indexedMessages: number;
}

export interface Settings {
  closeToTray: boolean;
  notifyNewMail: boolean;
  checkForUpdates: boolean;
}

export interface SettingsView {
  settings: Settings;
  /** `null` if the operating system can't tell. */
  startAtLogin: boolean | null;
  hasTray: boolean;
}

export interface UpdateStatus {
  isSupported: boolean;
  currentVersion: string;
  phase: "idle" | "checking" | "downloading" | "ready" | "installing";
  newVersion: string | null;
  hasChecked: boolean;
  error: string | null;
}

export interface AddressSuggestion {
  name: string;
  email: string;
  frequency: number;
}

export type ThemeMode = "light" | "dark";
export type TabThemeOverride = "inherit" | "light" | "dark";

export type OpenTab =
  | {
      id: "inbox";
      kind: "inbox";
      title: string;
    }
  | {
      id: string;
      kind: "message";
      title: string;
      messageId: number;
      accountId: number;
      threadId: string;
      themeOverride: TabThemeOverride;
    }
  | {
      id: string;
      kind: "compose";
      title: string;
      draftId: number | null;
      accountId: number;
      mode: "new" | "reply" | "reply_all" | "forward";
      replyToMessageId: number | null;
      initialTo: string;
      initialCc: string;
      initialBcc: string;
      initialAttachments: DraftAttachment[];
      /** Message whose files should be attached once the draft exists. */
      forwardFilesFrom: number | null;
      losesFormatting: boolean;
      initialSubject: string;
      initialBody: string;
    };

export interface ActiveMailbox {
  label: string;
  accountId: number | null;
  folderId: number | null;
  folderRole: string | null;
}
