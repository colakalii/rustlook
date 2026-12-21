import { tx } from "../i18n";
// İmza yardımcıları: kullanıcı HTML'ini güvenli hale getirme, düz metin
// sürümü ve yazma penceresindeki gövdeyi HTML'e çevirme.

const DROP = "script,style,iframe,object,embed,form,input,button,textarea,select,link,meta,base,svg,math";

/** Betik, olay öznitelikleri ve tehlikeli bağlantılar ayıklanır; `data:image` görseller kalır. */

/** Betik, olay öznitelikleri ve tehlikeli bağlantılar ayıklanır; `data:image` görseller kalır. */
export function cleanHtml(html: string): string {
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, "text/html");
  doc.body.querySelectorAll(DROP).forEach((n) => n.remove());
  doc.body.querySelectorAll("*").forEach((el) => {
    for (const attr of [...el.attributes]) {
      const name = attr.name.toLowerCase();
      const value = attr.value.trim().toLowerCase();
      if (name.startsWith("on")) el.removeAttribute(attr.name);
      else if ((name === "href" || name === "src") && value.startsWith("javascript:")) el.removeAttribute(attr.name);
      else if (name === "src" && value.startsWith("data:") && !value.startsWith("data:image/")) el.removeAttribute(attr.name);
    }
    if (el.tagName === "A") {
      el.setAttribute("target", "_blank");
      el.setAttribute("rel", "noopener noreferrer");
    }
  });
  return doc.body.innerHTML;
}

/** HTML'in düz metin karşılığı (metin/plain sürüm için). */

/** HTML'in düz metin karşılığı (metin/plain sürüm için). */
export function htmlToText(html: string): string {
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, "text/html");
  doc.body.querySelectorAll("br").forEach((br) => br.replaceWith("\n"));
  doc.body.querySelectorAll("p,div,li,tr,h1,h2,h3,h4").forEach((el) => el.append("\n"));
  doc.body.querySelectorAll("a[href]").forEach((a) => {
    const href = a.getAttribute("href") ?? "";
    if (href && !href.startsWith("mailto:") && a.textContent?.trim() !== href) a.append(` <${href}>`);
  });
  return (doc.body.textContent ?? "").replace(/[ \t]+\n/g, "\n").replace(/\n{3,}/g, "\n\n").trim();
}

const escape = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

/** Düz metni (yazma penceresi gövdesi) HTML paragrafına çevirir. */

/** Düz metni (yazma penceresi gövdesi) HTML paragrafına çevirir. */
export function textToHtml(text: string): string {
  const linked = escape(text).replace(/\bhttps?:\/\/[^\s<]+/g, (u) => `<a href="${u}">${u}</a>`);
  return linked.replace(/\r?\n/g, "<br>");
}

/** Gönderilecek tam HTML gövde. */

/** Gönderilecek tam HTML gövde. */
export function composeHtml(body: string, signatureHtml: string, quoted: string): string {
  const parts = [`<div>${textToHtml(body)}</div>`, `<br><div class="rustlook-signature">${signatureHtml}</div>`];
  if (quoted.trim()) parts.push(`<br><div style="border-left:2px solid #c9cdd3;padding-left:10px;color:#44505c">${textToHtml(quoted.trim())}</div>`);
  return `<div style="font-family:'Segoe UI',Calibri,Arial,sans-serif;font-size:14px;color:#1d232b">${parts.join("")}</div>`;
}

/** Görseli imzaya uygun boyuta küçültüp `data:` adresine çevirir (en çok 600 px genişlik). */

/** Görseli imzaya uygun boyuta küçültüp `data:` adresine çevirir (en çok 600 px genişlik). */
export async function imageToDataUrl(blob: Blob, maxWidth = 600): Promise<string> {
  const url = URL.createObjectURL(blob);
  try {
    const img = await new Promise<HTMLImageElement>((resolve, reject) => {
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = () => reject(new Error(tx("görsel okunamadı")));
      el.src = url;
    });
    const scale = Math.min(1, maxWidth / Math.max(1, img.naturalWidth));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(img.naturalWidth * scale));
    canvas.height = Math.max(1, Math.round(img.naturalHeight * scale));
    canvas.getContext("2d")?.drawImage(img, 0, 0, canvas.width, canvas.height);
    // Logolar genelde saydam/düz renkli: PNG; fotoğraf gibi büyükse JPEG.
    const png = canvas.toDataURL("image/png");
    return png.length > 400_000 ? canvas.toDataURL("image/jpeg", 0.85) : png;
  } finally {
    URL.revokeObjectURL(url);
  }
}

// Yalnızca Word/Outlook'a özgü, başka istemcide anlamı olmayan bildirimler
// atılır. Yazı tipi, boyut, satır aralığı, boşluk ve renk AYNEN korunur:
// imza oluşturuculardan gelen şablon nasıl görünüyorsa öyle kalmalı.
const DROP_STYLE = /^(mso-|tab-stops|layout-grid|text-autospace|word-wrap:\s*break-word\s*$)/i;

/** Metin HTML kaynağı gibi mi görünüyor ("HTML Kopyala" düğmeleri)? */

/** Metin HTML kaynağı gibi mi görünüyor ("HTML Kopyala" düğmeleri)? */
export function looksLikeHtml(text: string): boolean {
  const t = text.trim();
  return /^<(!doctype|html|table|div|p|span|body|a|b|strong|font|img|br)\b/i.test(t) && /<\/?[a-z][^>]*>\s*$/i.test(t);
}

/** `<style>` kurallarını (Word'ün `p.MsoNormal` gibi sınıfları) satır içi
 * `style`'a taşır; satır içinde zaten olan bildirimler önceliklidir. */

/** `<style>` kurallarını (Word'ün `p.MsoNormal` gibi sınıfları) satır içi
 * `style`'a taşır; satır içinde zaten olan bildirimler önceliklidir. */
function inlineStyleBlocks(doc: Document) {
  const css = [...doc.querySelectorAll("style")].map((s) => s.textContent ?? "").join("\n").replace(/<!--|-->/g, "");
  if (!css.trim()) return;
  let sheet: CSSStyleSheet;
  try {
    sheet = new CSSStyleSheet();
    sheet.replaceSync(css);
  } catch {
    return;
  }
  for (const rule of [...sheet.cssRules]) {
    if (!(rule instanceof CSSStyleRule)) continue;
    let targets: Element[];
    try {
      targets = [...doc.body.querySelectorAll(rule.selectorText)];
    } catch {
      continue;
    }
    const declarations = [...rule.style].map((name) => `${name}: ${rule.style.getPropertyValue(name)}`).join("; ");
    if (!declarations) continue;
    for (const el of targets) {
      const own = el.getAttribute("style");
      el.setAttribute("style", own ? `${declarations}; ${own}` : declarations);
    }
  }
}

/** Yapıştırılan HTML'i imzaya hazırlar: biçim korunur, yalnızca Office
 * çöpü ve tehlikeli içerik ayıklanır. `files`: panodaki görseller (Outlook/
 * Word görselleri `file:` adresiyle gelir; sırayla bunlarla değiştirilir). */

/** Yapıştırılan HTML'i imzaya hazırlar: biçim korunur, yalnızca Office
 * çöpü ve tehlikeli içerik ayıklanır. `files`: panodaki görseller (Outlook/
 * Word görselleri `file:` adresiyle gelir; sırayla bunlarla değiştirilir). */
export async function cleanPaste(html: string, files: File[]): Promise<{ html: string; missingImages: number }> {
  const doc = new DOMParser().parseFromString(html, "text/html");
  inlineStyleBlocks(doc);
  doc.querySelectorAll("style,meta,link,title,xml,script").forEach((n) => n.remove());
  // Word'ün <o:p> gibi ad alanlı etiketleri: içerik kalır, etiket gider.
  doc.body.querySelectorAll("*").forEach((el) => {
    if (el.tagName.includes(":")) el.replaceWith(...el.childNodes);
  });
  doc.body.querySelectorAll("[class],[lang],[style]").forEach((el) => {
    el.removeAttribute("class");
    el.removeAttribute("lang");
    const style = el.getAttribute("style");
    if (style !== null) {
      const kept = style.split(";").map((d) => d.trim()).filter((d) => d && !DROP_STYLE.test(d));
      if (kept.length) el.setAttribute("style", kept.join("; "));
      else el.removeAttribute("style");
    }
  });
  let missing = 0;
  const queue = [...files];
  for (const img of [...doc.body.querySelectorAll("img")]) {
    img.removeAttribute("v:shapes");
    const src = (img.getAttribute("src") ?? "").trim();
    if (/^data:image\//i.test(src) || /^https?:/i.test(src)) continue;
    const file = queue.shift();
    if (file) img.setAttribute("src", await imageToDataUrl(file));
    else { img.remove(); missing += 1; }
  }
  // VML yedekleri (Word görselleri için) ve koşullu yorumlar.
  doc.body.innerHTML = doc.body.innerHTML.replace(/<!--\[if[\s\S]*?<!\[endif\]-->/gi, "").replace(/<!--[\s\S]*?-->/g, "");
  return { html: cleanHtml(doc.body.innerHTML.trim()), missingImages: missing };
}

/** HTML'i imleç konumuna tarayıcının biçim "düzeltmesi" olmadan ekler
 * (`execCommand("insertHTML")` satır içi stilleri değiştirebiliyor). */

/** HTML'i imleç konumuna tarayıcının biçim "düzeltmesi" olmadan ekler
 * (`execCommand("insertHTML")` satır içi stilleri değiştirebiliyor). */
export function insertHtmlAtCursor(editor: HTMLElement, html: string) {
  const sel = window.getSelection();
  let range: Range;
  if (sel && sel.rangeCount && editor.contains(sel.getRangeAt(0).commonAncestorContainer)) {
    range = sel.getRangeAt(0);
  } else {
    range = document.createRange();
    range.selectNodeContents(editor);
    range.collapse(false);
  }
  range.deleteContents();
  const fragment = range.createContextualFragment(html);
  const last = fragment.lastChild;
  range.insertNode(fragment);
  if (last && sel) {
    const after = document.createRange();
    after.setStartAfter(last);
    after.collapse(true);
    sel.removeAllRanges();
    sel.addRange(after);
  }
}

/** HTML'deki uzak (http/https) görselleri `fetch` ile indirip gömülü
 * `data:` görsele çevirir; indirilemeyenler adresiyle kalır. */

/** HTML'deki uzak (http/https) görselleri `fetch` ile indirip gömülü
 * `data:` görsele çevirir; indirilemeyenler adresiyle kalır. */
export async function embedRemoteImages(html: string, fetch: (url: string) => Promise<string>): Promise<{ html: string; embedded: number; failed: number }> {
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, "text/html");
  let embedded = 0;
  let failed = 0;
  const cache = new Map<string, string | null>();
  for (const img of [...doc.body.querySelectorAll("img")]) {
    const src = (img.getAttribute("src") ?? "").trim();
    if (!/^https?:\/\//i.test(src)) continue;
    if (!cache.has(src)) {
      try {
        const data = await fetch(src);
        const comma = data.indexOf(",");
        const mime = /^data:([^;,]+)/.exec(data)?.[1] ?? "image/png";
        const bin = atob(data.slice(comma + 1));
        const bytes = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i);
        cache.set(src, await imageToDataUrl(new Blob([bytes], { type: mime })));
      } catch {
        cache.set(src, null);
      }
    }
    const url = cache.get(src);
    if (url) { img.setAttribute("src", url); embedded += 1; } else failed += 1;
  }
  return { html: doc.body.innerHTML, embedded, failed };
}
