//! Temizleme politikası.

/// Harici (ağdan yüklenen) içerik kararı.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RemoteContent {
    /// Harici görseller kaldırılır (varsayılan; gönderen güvenilir işaretlenene kadar).
    #[default]
    Block,
    /// Harici görsellere izin verilir; takip pikselleri yine de kaldırılır.
    Allow,
}

/// Bir temizleme işleminin politikası.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlPolicy {
    /// Harici görseller.
    pub remote_images: RemoteContent,
    /// `data:image/{png,gif,jpeg,webp}` gömülü görsellerine izin ver (SVG asla).
    pub allow_data_images: bool,
    /// `cid:` görsellerinin çevrileceği iç URL şeması (ör. `olr-blob:<belirteç>`).
    pub inline_scheme: &'static str,
    /// Bu boyuttan büyük girdiler reddedilir (bayt).
    pub max_input_bytes: usize,
    /// `<style>` bloklarını temizleyip kapsamlı olarak koru (atmak yerine).
    pub keep_style_blocks: bool,
    /// Çıktıyı saran ve tüm CSS seçicilerinin altına alındığı sınıf.
    pub scope_class: &'static str,
    /// `id` özniteliklerine ve `#kimlik` seçicilerine eklenen önek (DOM çakışmasını önler).
    pub id_prefix: &'static str,
}

impl Default for HtmlPolicy {
    fn default() -> Self {
        Self {
            remote_images: RemoteContent::Block,
            allow_data_images: true,
            inline_scheme: "olr-blob",
            max_input_bytes: 8 * 1024 * 1024,
            keep_style_blocks: true,
            scope_class: "olr-mail",
            id_prefix: "olr-m-",
        }
    }
}

/// İzin verilen etiketler: metin biçimlendirme, tablolar, listeler, görseller, bağlantılar.
pub(crate) const TAGS: &[&str] = &[
    "a", "abbr", "address", "b", "bdi", "bdo", "blockquote", "br", "caption", "center", "cite", "code", "col",
    "colgroup", "dd", "del", "details", "dfn", "div", "dl", "dt", "em", "figcaption", "figure", "font", "h1", "h2",
    "h3", "h4", "h5", "h6", "hr", "i", "img", "ins", "kbd", "li", "mark", "ol", "p", "pre", "q", "s", "samp",
    "small", "span", "strike", "strong", "sub", "summary", "sup", "table", "tbody", "td", "tfoot", "th", "thead",
    "time", "tr", "tt", "u", "ul", "var", "wbr",
];

/// İçeriğiyle birlikte atılan etiketler.
pub(crate) const CLEAN_CONTENT_TAGS: &[&str] = &[
    "script", "style", "title", "noscript", "template", "svg", "math", "iframe", "noembed", "noframes", "xmp", "textarea",
];

/// Tüm etiketlerde izinli öznitelikler (eski e-posta düzenleri için tablo öznitelikleri dahil).
pub(crate) const GENERIC_ATTRIBUTES: &[&str] = &[
    "align", "bgcolor", "border", "cellpadding", "cellspacing", "class", "color", "colspan", "dir", "face", "height", "id", "lang",
    "rowspan", "size", "style", "title", "valign", "width",
];

/// Etikete özgü öznitelikler.
pub(crate) const TAG_ATTRIBUTES: &[(&str, &[&str])] = &[("a", &["href"]), ("img", &["src", "alt"]), ("time", &["datetime"])];

/// `style` içinde izinli CSS özellikleri: hiçbiri ağdan kaynak yükleyemez
/// (`background`, `background-image`, `border-image`, `content`, `cursor` yok).
pub(crate) const STYLE_PROPERTIES: &[&str] = &[
    "background-color", "border", "border-bottom", "border-collapse", "border-color", "border-left",
    "border-radius", "border-right", "border-spacing", "border-style", "border-top", "border-width", "color",
    "direction", "display", "float", "font", "font-family", "font-size", "font-style", "font-variant",
    "font-weight", "height", "letter-spacing", "line-height", "list-style-type", "margin", "margin-bottom",
    "margin-left", "margin-right", "margin-top", "max-height", "max-width", "min-height", "min-width", "padding",
    "padding-bottom", "padding-left", "padding-right", "padding-top", "table-layout", "text-align",
    "text-decoration", "text-indent", "text-transform", "vertical-align", "white-space", "width", "word-break",
    "word-spacing",
];
