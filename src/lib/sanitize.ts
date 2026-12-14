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

/**
 * Detects whether visible link text looks like a URL or domain name that differs
 * from the actual `href` destination host (phishing / link spoofing).
 */
function detectClaimedHost(visibleText: string): string | null {
  const trimmed = visibleText.trim();
  if (!trimmed) return null;

  // Case 1: visible text starts with http(s)://
  if (/^https?:\/\//i.test(trimmed)) {
    try {
      return normalizeHost(new URL(trimmed).hostname);
    } catch {
      return null;
    }
  }

  // Case 2: visible text looks like a bare domain/path (e.g. "paypal.com/verify")
  const domainMatch = trimmed.match(
    /^([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)+)(?:[/:?#].*)?$/i
  );
  if (domainMatch) {
    return normalizeHost(domainMatch[1]);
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
        ? parsed.pathname
        : normalizeHost(parsed.hostname);
    const visibleText = (anchor.textContent ?? "").trim();
    const claimedHost =
      parsed.protocol === "mailto:" ? null : detectClaimedHost(visibleText);
    const isSpoofed = Boolean(
      claimedHost && actualHost && claimedHost !== actualHost
    );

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
          /url\(\s*['"]?(?:https?:)?\/\/[^)]+\)/gi,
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
