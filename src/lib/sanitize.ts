import DOMPurify from "dompurify";
import type { ThemeMode } from "../types/mail";

export interface ExtractedLink {
  href: string;
  text: string;
  host: string;
  isSpoofed: boolean;
  claimedHost: string | null;
}

export interface SanitizedEmailResult {
  srcDoc: string;
  blockedImageCount: number;
  links: ExtractedLink[];
}

const MAX_LINK_TEXT = 200;
const ALLOWED_SCHEMES = new Set(["http:", "https:", "mailto:"]);

/**
 * Validates that a URL uses an allowed external scheme (`http:`, `https:`, or `mailto:`).
 * Rejects `javascript:`, `file:`, `data:`, `vbscript:`, etc.
 */
export function isAllowedExternalUrl(rawHref: string): boolean {
  const trimmed = rawHref.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    return ALLOWED_SCHEMES.has(parsed.protocol.toLowerCase());
  } catch {
    return false;
  }
}

function normalizeHost(host: string): string {
  return host.toLowerCase().replace(/^www\./, "").replace(/\.$/, "");
}

/** Characters that take up no space, which could split up a domain unnoticed. */
const INVISIBLE =
  /[\0-\u0008\u000b\u000e-\u001f\u007f-\u009f\u00ad\u034f\u061c\u115f\u1160\u17b4\u17b5\u180b-\u180e\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufe00-\ufe0f\ufeff]/g;
/** What ends a word in link text, besides spaces. */
const SEPARATORS = /[\s<>()[\]{}"'“”‘’«»„|,;!*…→›–—]+/;
/** The ends of file names and the like, which aren't top-level domains. */
const NOT_DOMAINS = new Set(
  "css csv doc docx eml exe gif htm html ics jpeg jpg js json odt pdf php png ppt pptx rtf svg txt xls xlsx xml".split(
    " "
  )
);
const HIDDEN_STYLE =
  /(?:^|;)\s*(?:display\s*:\s*none|visibility\s*:\s*(?:hidden|collapse)|opacity\s*:\s*(?:0+(?:\.0*)?|\.0+)%?\s*(?:!|;|$)|(?:font-size|max-height|max-width)\s*:\s*(?:0+(?:\.0*)?|\.0+)(?:px|pt|em|rem|%)?\s*(?:!|;|$))/i;
const BLOCK_TAGS = new Set(
  "ADDRESS ARTICLE BLOCKQUOTE BR CENTER DD DIV DL DT H1 H2 H3 H4 H5 H6 HR IMG LI OL P PRE SECTION TABLE TBODY TD TH TR UL".split(
    " "
  )
);

/** The text of a link, with spaces where it breaks. Optionally leaves out what is styled to be hidden. */
function linkText(link: Element, withHidden: boolean): string {
  const parts: string[] = [];
  const read = (parent: Element) => {
    // DOMPurify's result is parsed again, which limits how deep elements are nested.
    for (const node of parent.childNodes) {
      if (node.nodeType === Node.TEXT_NODE) {
        parts.push(node.nodeValue ?? "");
      } else if (node instanceof Element) {
        const isHidden =
          node.hasAttribute("hidden") ||
          HIDDEN_STYLE.test((node.getAttribute("style") ?? "").slice(0, 2000));
        if (isHidden && !withHidden) continue;
        const isBlock = BLOCK_TAGS.has(node.tagName);
        if (isBlock) parts.push(" ");
        read(node);
        if (isBlock) parts.push(" ");
      }
    }
  };
  read(link);
  return parts.join("").replace(INVISIBLE, "").normalize("NFKC");
}

/** The host in the form browsers use, so that different spellings are the same. */
function canonicalHost(host: string): string | null {
  try {
    return new URL(`http://${host}`).hostname.toLowerCase();
  } catch {
    return null;
  }
}

function canonicalAddress(address: string): string {
  const at = address.lastIndexOf("@");
  const host = canonicalHost(address.slice(at + 1));
  return `${address.slice(0, at + 1)}${host ?? address.slice(at + 1)}`.toLowerCase();
}

interface Claims {
  hosts: Set<string>;
  addresses: Set<string>;
}

/** Cuts off the end that has none of `kept`. An expression for this could take very long. */
function trimEnd(text: string, kept: RegExp): string {
  let end = text.length;
  while (end > 0 && !kept.test(text[end - 1])) end--;
  return text.slice(0, end);
}

/** Collects every domain and email address in link text, wherever they are in it. */
function readClaims(text: string, claims: Claims) {
  // Browsers accept "。" as a dot. Between other scripts it more likely ends a sentence.
  const dotted = text.replace(/([a-z0-9-])\u3002(?=[a-z0-9])/gi, "$1.");
  for (const raw of dotted.split(SEPARATORS)) {
    const word = raw.slice(0, 2000);
    const start = word.search(/https?:/i);
    if (start < 0) {
      readBareClaims(word, claims);
    } else if (!readBareClaims(word.slice(0, start), claims)) {
      // Not if it follows a domain: then it's only part of that address.
      readUrlClaim(word.slice(start).replace(/^https?:[\\/]*/i, ""), claims);
    }
  }
}

/** Reads the host of a URL. As it was marked as one, the host can be anything. */
function readUrlClaim(rest: string, claims: Claims) {
  const authority = rest.replace(/\u3002(?=[a-z0-9])/gi, ".").split(/[/\\?#]/, 1)[0];
  const domain = trimEnd(
    authority.slice(authority.lastIndexOf("@") + 1),
    /[^\p{P}\p{S}\p{Z}]/u
  );
  const host = domain && canonicalHost(domain);
  if (host) claims.hosts.add(normalizeHost(host));
}

/** Reads domains and addresses without "https:". Returns whether there are any. */
function readBareClaims(text: string, claims: Claims): boolean {
  let isFound = false;
  for (const raw of text.split("\u3002")) {
    const word = raw.replace(/^[^\p{L}\p{N}]+/u, "");
    if (!word.includes(".")) continue;
    const authority = word.match(/^[\p{L}\p{M}\p{N}_.:@%+-]*/u)?.[0] ?? "";
    const at = authority.lastIndexOf("@");
    const withoutPort = authority
      .slice(at + 1)
      .replace(/:\d*$/, "")
      .replace(/^.*:/, "");
    const domain = trimEnd(withoutPort, /[^.-]/);
    const labels = domain.split(".");
    const last = labels[labels.length - 1].toLowerCase();
    const isDomain =
      labels.length > 1 &&
      labels.every((l) => /^[\p{L}\p{M}\p{N}_-]+$/u.test(l)) &&
      /^(?:[\p{L}\p{M}]{2,}|xn--[a-z0-9-]+)$/u.test(last) &&
      !(NOT_DOMAINS.has(last) && at < 0);
    const host = isDomain ? canonicalHost(domain) : null;
    if (!host) continue;
    isFound = true;
    if (at > 0) {
      const name = authority.slice(0, at).replace(/^mailto:/i, "");
      claims.addresses.add(`${name.toLowerCase()}@${host}`);
    } else {
      claims.hosts.add(normalizeHost(host));
    }
  }
  return isFound;
}

/** Whether both belong together: the same or one within the other, such as `login.example.com`. */
function isSameSite(a: string, b: string): boolean {
  return a === b || a.endsWith(`.${b}`) || b.endsWith(`.${a}`);
}

function decode(raw: string): string {
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

/** Everyone a `mailto:` link writes to. */
function mailRecipients(url: URL): string[] {
  const fields = url.search
    .slice(1)
    .split("&")
    .map((f) => f.split(/=(.*)/s, 2))
    .filter(([name]) => /^(?:to|cc|bcc)$/i.test(decode(name)))
    .map(([, value]) => value ?? "");
  return [url.pathname, ...fields]
    .flatMap((list) => decode(list).split(/[,;]/))
    .map((address) => address.trim())
    .filter(Boolean)
    .map(canonicalAddress);
}

/**
 * Returns a domain or address that the text of a link shows but that the link doesn't lead to
 * (phishing / link spoofing).
 */
function findFalseClaim(link: Element, url: URL): string | null {
  const claims: Claims = { hosts: new Set(), addresses: new Set() };
  readClaims(linkText(link, false), claims);
  // In case something that looks hidden isn't.
  readClaims(linkText(link, true), claims);
  if (url.protocol === "mailto:") {
    const recipients = mailRecipients(url);
    const hosts = recipients.map((r) =>
      normalizeHost(r.slice(r.lastIndexOf("@") + 1))
    );
    // With addresses as text, exactly those should get the message. If only some did, the others
    // could be there in a way that nobody sees.
    const isExact =
      recipients.every((r) => claims.addresses.has(r)) &&
      [...claims.addresses].every((a) => recipients.includes(a));
    if (claims.addresses.size > 0 && !isExact) {
      return [...claims.addresses].join(", ").slice(0, MAX_LINK_TEXT);
    }
    for (const claimed of claims.hosts) {
      if (!hosts.every((h) => isSameSite(h, claimed))) return claimed;
    }
    return null;
  }
  // Addresses don't count here: "you@example.com" often links to the sender's own settings.
  const actual = normalizeHost(url.hostname);
  for (const claimed of claims.hosts) {
    if (!isSameSite(actual, claimed)) return claimed;
  }
  return null;
}

/**
 * Sanitizes HTML email content with DOMPurify, strips remote stylesheets/fonts/media/embeds,
 * blocks remote images / tracking pixels by default, validates link schemes, and flags
 * spoofed domain mismatches. Returns a complete `srcDoc` for a strictly sandboxed `<iframe>`.
 */
export function buildSanitizedEmailSrcDoc(
  rawHtml: string,
  allowRemoteImages: boolean,
  effectiveTheme: ThemeMode
): SanitizedEmailResult {
  const clean = DOMPurify.sanitize(rawHtml, {
    USE_PROFILES: { html: true },
    FORBID_TAGS: [
      "script",
      "iframe",
      "object",
      "embed",
      "applet",
      "form",
      "input",
      "button",
      "meta",
      "base",
      "link",
      "style",
      "audio",
      "video",
      "source",
      "track",
      "svg",
      "math",
    ],
    FORBID_ATTR: [
      "onerror",
      "onload",
      "onclick",
      "onmouseover",
      "onfocus",
      "formaction",
      "xlink:href",
    ],
  });

  const parser = new DOMParser();
  const doc = parser.parseFromString(clean, "text/html");
  let blockedImageCount = 0;
  const links: ExtractedLink[] = [];
  const linksByHref = new Map<string, ExtractedLink>();

  // Validate links, add hover destination tooltip, and flag domain spoofing
  doc.querySelectorAll("a").forEach((anchor) => {
    const rawHref = (anchor.getAttribute("href") ?? "").trim();
    if (!isAllowedExternalUrl(rawHref)) {
      anchor.removeAttribute("href");
      anchor.setAttribute("title", "Blocked unsafe link");
      return;
    }

    const parsed = new URL(rawHref);
    const canonicalHref = parsed.href;
    const actualHost =
      parsed.protocol === "mailto:"
        ? decode(parsed.pathname)
        : normalizeHost(parsed.hostname);
    const visibleText = linkText(anchor, false)
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, MAX_LINK_TEXT);
    const claimedHost = findFalseClaim(anchor, parsed);
    const isSpoofed = claimedHost !== null;

    // Strip navigable href/target so clicking inside the sandboxed iframe can never
    // navigate the frame directly or bypass the phishing confirmation / native URL validator.
    anchor.removeAttribute("href");
    anchor.removeAttribute("target");
    anchor.removeAttribute("rel");
    anchor.setAttribute("data-safe-href", canonicalHref);
    anchor.setAttribute(
      "title",
      isSpoofed
        ? `WARNING: Destination mismatch — actually links to ${canonicalHref} (use the Links bar below to open)`
        : `Destination: ${canonicalHref} (use the Links bar below to open in system browser)`
    );
    const existingStyle = anchor.getAttribute("style") ?? "";
    anchor.setAttribute(
      "style",
      `${existingStyle}${existingStyle && !existingStyle.trim().endsWith(";") ? ";" : ""}cursor:help;text-decoration:underline;`
    );

    if (isSpoofed) {
      const badge = doc.createElement("span");
      badge.textContent = ` [⚠ links to ${actualHost}]`;
      badge.setAttribute(
        "style",
        "color:#dc2626;font-weight:600;font-size:11px;background:#fef2f2;padding:1px 4px;border-radius:3px;margin-left:3px;"
      );
      anchor.insertAdjacentElement("afterend", badge);
    }

    const existing = linksByHref.get(canonicalHref);
    if (!existing) {
      const entry: ExtractedLink = {
        href: canonicalHref,
        text: visibleText || canonicalHref,
        host: actualHost,
        isSpoofed,
        claimedHost,
      };
      linksByHref.set(canonicalHref, entry);
      links.push(entry);
    } else if (isSpoofed && !existing.isSpoofed) {
      // Never let a benign earlier anchor mask a spoofed later anchor to the same URL
      existing.isSpoofed = true;
      existing.claimedHost = claimedHost;
      if (visibleText) existing.text = visibleText;
    }
  });

  if (!allowRemoteImages) {
    doc.querySelectorAll("img").forEach((img) => {
      const src = (img.getAttribute("src") ?? "").trim();
      const srcset = (img.getAttribute("srcset") ?? "").trim();
      if (
        /^(?:https?:)?\/\//i.test(src) ||
        /(?:https?:)?\/\//i.test(srcset)
      ) {
        blockedImageCount += 1;
        img.removeAttribute("src");
        img.removeAttribute("srcset");
        img.setAttribute("data-blocked-img", "true");
        img.setAttribute(
          "style",
          "display:inline-block;padding:6px 10px;border:1px dashed #94a3b8;border-radius:4px;font-size:11px;color:#64748b;background:rgba(148,163,184,0.08);"
        );
      }
    });

    // Strip remote CSS url(...) and @import in inline styles
    doc.querySelectorAll("[style]").forEach((el) => {
      const style = el.getAttribute("style") ?? "";
      let nextStyle = style;
      if (/url\(\s*['"]?(?:https?:)?\/\//i.test(nextStyle)) {
        blockedImageCount += 1;
        nextStyle = nextStyle.replace(
          // Doesn't look past another "(", which could take very long if there are many.
          /url\(\s*['"]?(?:https?:)?\/\/[^()]*\)?/gi,
          "none"
        );
      }
      if (/@import/i.test(nextStyle)) {
        nextStyle = nextStyle.replace(/@import[^;]*;?/gi, "");
      }
      if (nextStyle !== style) {
        el.setAttribute("style", nextStyle);
      }
    });
  }

  const themeCss =
    effectiveTheme === "dark"
      ? `
        html, body {
          background-color: #0f172a;
          color: #e2e8f0;
          color-scheme: dark;
        }
        a { color: #60a5fa; }
        body > div[style*="background: #ffffff"],
        body > div[style*="background:#ffffff"],
        body > div[style*="background-color: #ffffff"] {
          background: #1e293b !important;
          color: #e2e8f0 !important;
          border-color: #334155 !important;
        }
        body h1, body h2, body h3, body p, body td, body span {
          color: inherit;
        }
      `
      : `
        html, body {
          background-color: #ffffff;
          color: #0f172a;
          color-scheme: light;
        }
        a { color: #2563eb; }
      `;

  const cspImgSrc = allowRemoteImages
    ? "img-src https: http: data: blob:;"
    : "img-src data:;";

  const srcDoc = `<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; font-src 'none'; connect-src 'none'; media-src 'none'; object-src 'none'; frame-src 'none'; form-action 'none'; base-uri 'none'; ${cspImgSrc}" />
    <style>
      * { box-sizing: border-box; }
      html, body {
        margin: 0;
        padding: 16px 20px;
        font-family: -apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", Roboto, sans-serif;
        font-size: 14px;
        line-height: 1.6;
        word-wrap: break-word;
      }
      img { max-width: 100%; height: auto; }
      pre, code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12.5px; }
      blockquote {
        margin: 8px 0;
        padding-left: 12px;
        border-left: 3px solid #94a3b8;
        opacity: 0.85;
      }
      ${themeCss}
    </style>
  </head>
  <body>${doc.body.innerHTML}</body>
</html>`;

  return { srcDoc, blockedImageCount, links };
}

/**
 * Sanitizes Tantivy's `<b>...</b>` highlighted snippet HTML safely.
 */
export function sanitizeSnippetHtml(snippetHtml: string): string {
  return DOMPurify.sanitize(snippetHtml, {
    ALLOWED_TAGS: ["b"],
    ALLOWED_ATTR: [],
  });
}
