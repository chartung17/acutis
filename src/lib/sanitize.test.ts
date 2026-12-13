import { describe, expect, it } from "vitest";
import {
  buildSanitizedEmailSrcDoc,
  sanitizeSnippetHtml,
} from "./sanitize";

describe("buildSanitizedEmailSrcDoc", () => {
  it("strips scripts, iframes, and inline event handlers", () => {
    const dirty = `
      <div>
        <script>alert("xss")</script>
        <iframe src="https://evil.example"></iframe>
        <p onclick="steal()">Hello</p>
        <a href="https://acutis.dev">Acutis</a>
      </div>
    `;
    const { srcDoc } = buildSanitizedEmailSrcDoc(dirty, false, "light");

    expect(srcDoc).not.toContain("<script");
    expect(srcDoc).not.toContain("<iframe");
    expect(srcDoc).not.toContain("onclick");
    expect(srcDoc).toContain("Hello");
    expect(srcDoc).toContain('target="_blank"');
    expect(srcDoc).toContain('rel="noopener noreferrer"');
  });

  it("blocks remote images and CSS background URLs by default", () => {
    const html = `
      <div style="background-image: url('https://tracker.example/pixel.gif')">
        <img src="https://cdn.example/banner.png" alt="Banner" />
        <img src="http://tracker.example/open.gif" alt="Pixel" />
        <img src="data:image/png;base64,AAAA" alt="Inline" />
      </div>
    `;

    const blocked = buildSanitizedEmailSrcDoc(html, false, "light");
    expect(blocked.blockedImageCount).toBe(3);
    expect(blocked.srcDoc).not.toContain("https://cdn.example/banner.png");
    expect(blocked.srcDoc).not.toContain("http://tracker.example/open.gif");
    expect(blocked.srcDoc).not.toContain("https://tracker.example/pixel.gif");
    expect(blocked.srcDoc).toContain("data:image/png;base64,AAAA");
    expect(blocked.srcDoc).toContain("img-src data:;");

    const allowed = buildSanitizedEmailSrcDoc(html, true, "light");
    expect(allowed.blockedImageCount).toBe(0);
    expect(allowed.srcDoc).toContain("https://cdn.example/banner.png");
    expect(allowed.srcDoc).toContain("img-src https: http: data: blob:;");
  });

  it("injects light or dark theme styles per effectiveTheme", () => {
    const light = buildSanitizedEmailSrcDoc("<p>Hi</p>", false, "light");
    const dark = buildSanitizedEmailSrcDoc("<p>Hi</p>", false, "dark");

    expect(light.srcDoc).toContain("color-scheme: light;");
    expect(dark.srcDoc).toContain("color-scheme: dark;");
  });
});

describe("sanitizeSnippetHtml", () => {
  it("preserves Tantivy <b> highlight tags and strips everything else", () => {
    const raw = `Q4 <b>Infrastructure</b> <script>bad()</script><img src=x onerror=1>`;
    expect(sanitizeSnippetHtml(raw)).toBe("Q4 <b>Infrastructure</b> ");
  });
});
