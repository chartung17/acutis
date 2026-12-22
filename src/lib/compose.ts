import type { MessageDetail } from "../types/mail";

/** Splits a recipient list on commas outside quotes and angle brackets. */
export function splitAddresses(field: string): string[] {
  const parts: string[] = [];
  let current = "";
  let quoted = false;
  let angle = false;
  for (let i = 0; i < field.length; i++) {
    const c = field[i];
    if (quoted && c === "\\") {
      current += c + (field[++i] ?? "");
      continue;
    }
    if (c === '"') quoted = !quoted;
    else if (!quoted && c === "<") angle = true;
    else if (!quoted && c === ">") angle = false;
    if (c === "," && !quoted && !angle) {
      parts.push(current);
      current = "";
    } else {
      current += c;
    }
  }
  parts.push(current);
  return parts.map((p) => p.trim()).filter(Boolean);
}

/** The bare address of `Name <address>`, lowercased for comparison. */
export function addressOf(mailbox: string): string {
  const match = /<([^<>]*)>\s*$/.exec(mailbox);
  return (match ? match[1] : mailbox).trim().toLowerCase();
}

/** Who a reply goes to, leaving out the user's own addresses and duplicates. */
export function replyRecipients(
  msg: Pick<MessageDetail, "fromAddr" | "replyTo" | "toAddrs" | "ccAddrs">,
  ownAddresses: string[],
  all: boolean
): { to: string; cc: string } {
  const own = new Set(ownAddresses.map((a) => a.toLowerCase()));
  const seen = new Set<string>();
  const pick = (mailboxes: string[]) =>
    mailboxes.filter((m) => {
      const address = addressOf(m);
      if (own.has(address) || seen.has(address)) return false;
      seen.add(address);
      return true;
    });

  // Replying to one's own message continues the conversation with its recipients.
  const isOwn = own.has(msg.fromAddr.toLowerCase());
  const sender = splitAddresses(msg.replyTo || msg.fromAddr);
  const originalTo = splitAddresses(msg.toAddrs);
  let to = pick(isOwn ? originalTo : all ? [...sender, ...originalTo] : sender);
  const cc = all ? pick(splitAddresses(msg.ccAddrs)) : [];
  // Mail to oneself has nobody else to reply to.
  if (to.length === 0 && cc.length === 0) to = sender;
  return { to: to.join(", "), cc: cc.join(", ") };
}
