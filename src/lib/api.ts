import { invoke } from "@tauri-apps/api/core";
import type {
  Account,
  AddressSuggestion,
  Draft,
  DraftInput,
  Folder,
  IndexStatus,
  MessageDetail,
  MessageListPage,
  MessageListQuery,
  SearchQueryRequest,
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

  getThreadMessages: (accountId: number, threadId: string) =>
    invoke<MessageDetail[]>("get_thread_messages", { accountId, threadId }),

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

  autocompleteAddresses: (prefix: string, limit = 8) =>
    invoke<AddressSuggestion[]>("autocomplete_addresses", { prefix, limit }),

  openExternalUrl: (url: string) =>
    invoke<void>("open_external_url", { url }),
};
