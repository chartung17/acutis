import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  AttachmentInfo,
  Account,
  AccountSyncStatus,
  AddressSuggestion,
  Draft,
  DraftAttachment,
  DraftInput,
  Folder,
  IndexStatus,
  MessageDetail,
  MessageListPage,
  MessageListQuery,
  NewAccount,
  SearchQueryRequest,
  ServerSettings,
  Settings,
  SettingsView,
  UpdateStatus,
} from "../types/mail";

export const api = {
  listAccounts: () => invoke<Account[]>("list_accounts"),

  listFolders: (accountId: number | null = null) =>
    invoke<Folder[]>("list_folders", { accountId }),

  listMessages: (query: MessageListQuery) =>
    invoke<MessageListPage>("list_messages", { query }),

  searchMessages: (request: SearchQueryRequest) =>
    invoke<MessageListPage>("search_messages", { request }),

  getMessageDetail: (messageId: number) =>
    invoke<MessageDetail>("get_message_detail", { messageId }),

  /** `messageId` is the message the conversation was opened from. */
  getThreadMessages: (accountId: number, threadId: string, messageId: number) =>
    invoke<MessageDetail[]>("get_thread_messages", {
      accountId,
      threadId,
      messageId,
    }),

  setMessagesRead: (ids: number[], isRead: boolean) =>
    invoke<number>("set_messages_read", { ids, isRead }),

  setThreadRead: (
    accountId: number,
    threadId: string,
    isRead: boolean,
    folderId: number | null = null,
    folderRole: string | null = null
  ) =>
    invoke<number>("set_thread_read", {
      accountId,
      threadId,
      isRead,
      folderId,
      folderRole,
    }),

  setMessagesStarred: (ids: number[], isStarred: boolean) =>
    invoke<number>("set_messages_starred", { ids, isStarred }),

  archiveMessages: (ids: number[]) =>
    invoke<number>("archive_messages", { ids }),

  deleteMessages: (ids: number[], fromTrash = false) =>
    invoke<number>("delete_messages", { ids, fromTrash }),

  seedMockMessages: (count: number) =>
    invoke<number>("seed_mock_messages", { count }),

  getIndexStatus: () => invoke<IndexStatus>("get_index_status"),

  saveDraft: (input: DraftInput) => invoke<Draft>("save_draft", { input }),

  listDrafts: (accountId: number | null = null) =>
    invoke<Draft[]>("list_drafts", { accountId }),

  deleteDraft: (draftId: number) => invoke<void>("delete_draft", { draftId }),

  /** Syncing doesn't remove open drafts, even if they are deleted on another device. */
  setOpenDrafts: (draftIds: number[]) =>
    invoke<void>("set_open_drafts", { draftIds }),

  autocompleteAddresses: (prefix: string, limit = 8) =>
    invoke<AddressSuggestion[]>("autocomplete_addresses", { prefix, limit }),

  openExternalUrl: (url: string) =>
    invoke<void>("open_external_url", { url }),

  /** Fails if the draft was not sent. "unknown" means it may have been, now or earlier. */
  sendDraft: (draftId: number, resend = false) =>
    invoke<"sent" | "unknown">("send_draft", { draftId, resend }),

  /** Attaches a file and resolves to all of the draft's attachments. */
  addDraftAttachment: async (draftId: number, file: File) =>
    invoke<DraftAttachment[]>(
      "add_draft_attachment",
      new Uint8Array(await file.arrayBuffer()),
      {
        headers: {
          "draft-id": String(draftId),
          "file-name": encodeURIComponent(file.name),
          "file-type": encodeURIComponent(
            file.type || "application/octet-stream"
          ),
        },
      }
    ),

  removeDraftAttachment: (attachmentId: number) =>
    invoke<void>("remove_draft_attachment", { attachmentId }),

  attachFromMessage: (draftId: number, messageId: number) =>
    invoke<DraftAttachment[]>("attach_from_message", { draftId, messageId }),

  suggestServerSettings: (email: string) =>
    invoke<ServerSettings | null>("suggest_server_settings", { email }),

  addAccount: (account: NewAccount) =>
    invoke<number>("add_account", { account }),

  googleSignInAvailable: () => invoke<boolean>("google_sign_in_available"),

  /** Resolves once the user has finished in their browser. */
  /** Fails if the user signs in with another address than `email`. */
  signInWithGoogle: (
    accountId: number | null,
    email: string,
    displayName: string
  ) =>
    invoke<number>("sign_in_with_google", { accountId, email, displayName }),

  cancelGoogleSignIn: () => invoke<void>("cancel_google_sign_in"),

  updateAccountPassword: (accountId: number, password: string) =>
    invoke<void>("update_account_password", { accountId, password }),

  removeAccount: (accountId: number) =>
    invoke<void>("remove_account", { accountId }),

  removeDemoData: () => invoke<number>("remove_demo_data"),

  syncNow: (accountId: number | null = null) =>
    invoke<void>("sync_now", { accountId }),

  getSyncStatuses: () => invoke<AccountSyncStatus[]>("get_sync_statuses"),

  loadFullMessage: (messageId: number) =>
    invoke<MessageDetail>("load_full_message", { messageId }),

  /** Asks first if the file is risky. Resolves to its path, or null if the user declined. */
  saveAttachment: (att: AttachmentInfo) =>
    invoke<string | null>("save_attachment", {
      messageId: att.messageId,
      attachmentId: att.id,
      filename: att.filename,
    }),

  getSettings: () => invoke<SettingsView>("get_settings"),

  changeSetting: (setting: keyof Settings, on: boolean) =>
    invoke<void>("change_setting", { setting, on }),

  setStartAtLogin: (enabled: boolean) =>
    invoke<void>("set_start_at_login", { enabled }),

  /** Answers `onQuitRequested`. Resolves to whether the app is closing now. */
  draftsSaved: (request: number, saved: boolean) =>
    invoke<boolean>("drafts_saved", { request, saved }),

  getUpdateStatus: () => invoke<UpdateStatus>("get_update_status"),

  checkForUpdate: () => invoke<void>("check_for_update"),

  downloadUpdate: () => invoke<void>("download_update"),

  /** Restarts the app. Save open drafts first. */
  installUpdate: () => invoke<void>("install_update"),

  onUpdateStatus: (handler: (status: UpdateStatus) => void) =>
    listen<UpdateStatus>("update-status", (e) => handler(e.payload)),

  /** Drafts in `ignoredSends` needn't be saved even if they are still being sent. */
  onQuitRequested: (
    handler: (quit: { request: number; ignoredSends: number[] }) => void
  ) =>
    listen<{ request: number; ignoredSends: number[] }>("quit-requested", (e) =>
      handler(e.payload)
    ),

  /** The app doesn't wait for the answer to this request any more. */
  onQuitCancelled: (handler: (request: number) => void) =>
    listen<number>("quit-cancelled", (e) => handler(e.payload)),

  /** The user clicked a notification about one message, or about several (`null`). */
  onOpenMail: (handler: (messageId: number | null) => void) =>
    listen<number | null>("open-mail", (e) => handler(e.payload)),

  onSyncStatus: (handler: (status: AccountSyncStatus) => void) =>
    listen<AccountSyncStatus>("sync-status", (e) => handler(e.payload)),

  onMailChanged: (handler: (accountId: number) => void) =>
    listen<number>("mail-changed", (e) => handler(e.payload)),
};
