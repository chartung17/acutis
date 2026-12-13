import DOMPurify from "dompurify";
import type { ThemeMode } from "../types/mail";

export interface SanitizedEmailResult {
  srcDoc: string;
  blockedImageCount: number;
}

/**
 * Sanitizes HTML email content with DOMPurify and blocks remote images / tracking pixels
 * by default unless `allowRemoteImages` is true. Returns a complete `srcDoc` suitable for
 * rendering inside a sandboxed `<iframe>`.
 */
export function buildSanitizedEmailSrcDoc(
  rawHtml: string,
  allowRemoteImages: boolean,
  effectiveTheme: ThemeMode
): SanitizedEmailResult {
  const clean = DOMPurify.sanitize(rawHtml, {
    USE_PROFILES: { html: true },
    FORBID_TAGS: ["script", "iframe", "object", "embed", "form", "input", "button", "meta", "base"],
    FORBID_ATTR: ["onerror", "onload", "onclick", "onmouseover", "onfocus"],
    ADD_ATTR: ["target"],
  });

  const parser = new DOMParser();
  const doc = parser.parseFromString(clean, "text/html");
  let blockedImageCount = 0;

  // Enforce safe external links
  doc.querySelectorAll("a").forEach((anchor) => {
    anchor.setAttribute("target", "_blank");
    anchor.setAttribute("rel", "noopener noreferrer");
  });

  if (!allowRemoteImages) {
    doc.querySelectorAll("img").forEach((img) => {
      const src = img.getAttribute("src") ?? "";
      const srcset = img.getAttribute("srcset") ?? "";
      if (/^https?:\/\//i.test(src) || /https?:\/\//i.test(srcset)) {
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

    // Strip remote background-image urls in inline styles
    doc.querySelectorAll("[style]").forEach((el) => {
      const style = el.getAttribute("style") ?? "";
      if (/url\(\s*['"]?https?:\/\//i.test(style)) {
        blockedImageCount += 1;
        el.setAttribute(
          "style",
          style.replace(/url\(\s*['"]?https?:\/\/[^)]+\)/gi, "none")
        );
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
        /* Soften hardcoded white-background email cards when user keeps dark mode active */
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

  const cspImgSrc = allowRemoteImages ? "img-src https: http: data: blob:;" : "img-src data:;";

  const srcDoc = `<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; ${cspImgSrc}" />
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

  return { srcDoc, blockedImageCount };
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
