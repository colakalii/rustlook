<p align="center">
  <img src="apps/desktop/src-tauri/icons/128x128.png" width="96" alt="Rustlook logosu">
</p>

<h1 align="center">Rustlook</h1>

<p align="center">
  Rust ile yazılmış, hızlı ve yerel öncelikli masaüstü e-posta ve takvim istemcisi.<br>
  Klasik masaüstü düzeni, Outlook PST dosyalarıyla uyumlu, postalarınız güvenle kendi diskinizde.
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Türkçe</b>
</p>

---

![Rustlook ana pencere](docs/screenshots/mail-tr.png)

## Neden Rustlook?

Rustlook, sürekli bozulan PST dosyalarından kurtulmak için doğdu. Mevcut Outlook PST
dosyalarınızı içe aktarır; her iletiyi, eki ve takvim öğesini çökmeye dayanıklı, şifreli bir
yerel veritabanında tutar; standart posta sunucularıyla (IMAP, POP3, SMTP, Gmail) konuşur ve
şerit, klasör bölmesi ve okuma bölmesinden oluşan klasik bir masaüstü posta düzeni kullanır. Çekirdek Rust ile, arayüz [Tauri 2](https://tauri.app)
ve React ile yazıldı; kurulum dosyası yaklaşık 10 MB'tır ve uygulama bir anda açılır.

> **Rustlook bağımsız bir açık kaynak projedir; Microsoft Corporation ile bağlantılı değildir,
> Microsoft tarafından onaylanmaz ya da desteklenmez.** Microsoft, Outlook ve Microsoft 365,
> Microsoft şirketler grubunun ticari markalarıdır; burada yalnızca dosya ve hizmet uyumluluğunu
> (ör. PST içe aktarma) anlatmak için geçer. Rustlook bir Outlook kopyası değildir; Microsoft'a
> ait kod, simge ya da görsel içermez.

## Özellikler

### Posta
- **IMAP**: IDLE ile anlık bildirim, CONDSTORE/QRESYNC, ilk eşitlemede önce en yeni iletiler,
  eski postalar arka planda 1.000'lik partilerle tamamlanır.
- **POP3**: komut ardışıklama (pipelining), UIDL defteri, "sunucuda kopya bırak", isteğe bağlı
  "N gün sonra sunucudan sil" ve "şu tarihten eski iletileri indirme" süzgeci.
- **SMTP**: kendi akış tabanlı istemcisi; gönderilen ileti *Gönderilmiş Öğeler*'e kaydedilir
  (IMAP APPEND).
- Gmail ve Google Workspace için **Google ile oturum açma** (OAuth 2.0 + PKCE) ya da her sağlayıcı
  için uygulama şifresi. Gmail, Outlook.com, Yahoo, Yandex ve iCloud için hazır ayarlar.
- Klasör yönetimi (oluştur, yeniden adlandır, sil, sürükle-bırak), Sık Kullanılanlar, Önemsiz ve
  Arşiv klasörleri.
- HTML imzalı zengin ileti penceresi (Word, Outlook veya imza oluşturuculardan yapıştırma),
  satır içi görseller, 25 MB'a kadar ek ve alıcı önerileri.
- **Outlook'un otomatik tamamlama listesini içe aktarır** (`Stream_Autocomplete_*.dat` ve `.nk2`).
- Ayrı pencerede ileti açma, yazdırma, yanıtla / tümünü yanıtla / ilet, takip bayrakları ve
  anımsatıcılar.
- Gelen **ve** giden posta için **kurallar**: taşı, kopyala, bayrakla, ilet, otomatik yanıt,
  bildirim; döngü koruması (RFC 3834), ilk eşleşen kural kazanır.
- Hesap başına **tam metin arama** (tantivy): `from:`, `to:`, `subject:`, `has:attachment`,
  `is:unread`, tarih aralığı ve Türkçe karakter katlama; kapsam: klasör, posta kutusu ya da tümü.
- **Günlük istatistikler**: gelen, okunan, yanıt bekleyen, bülten; hesap bazında.
- Gizlilik: uzak görseller siz izin verene kadar engellenir; HTML sıfır güven ilkesiyle
  temizlenir (kapsamlı CSS dahil).

### Takvim ve toplantılar
- Mini aylık takvimle haftalık görünüm, iCalendar/iTIP davetleri (kabul, belirsiz, reddet),
  yinelenen etkinlikler (RRULE/EXDATE) ve anımsatıcılar.
- Tek tıkla davetli **Google Meet** (Google Calendar API) ve **Microsoft Teams** (Microsoft Graph)
  toplantısı.

### Veri güvenliği
- Tek yazıcı aktörlü SQLite (WAL), çökme kurtarma ve **SQLCipher şifreleme**; ileti gövdeleri
  şifreli, içerik adresli bir blob deposunda durur.
- Yarıda kalırsa kaldığı yerden süren **Outlook PST dosyalarını içe aktarma** (posta, takvim, kişiler, kişi
  grupları, görevler, notlar). Çekirdek mbox/EML dışa aktarımı da yapar.
- **Şifreli otomatik yedekler** (her gün / 3 günde bir / her hafta), saklanacak yedek sayısıyla.
- *Dosya → Veri dosyaları*'ndan tüm veri deposunu başka bir diske taşıma; taşıma doğrulanır,
  hata olursa geri alınır.
- Parolalar ve oturum anahtarları veritabanında değil, işletim sisteminin kimlik kasasında
  (Windows Kimlik Bilgisi Yöneticisi) tutulur.
- Güvenlik çekirdeğinde S/MIME ve OpenPGP desteği.

### Masaüstü
- Şerit, klasör bölmesi, okuma bölmesi (sağda / altta / kapalı) ve durum çubuğu.
- Kapatınca bildirim alanına küçülüp posta almaya devam etme; otomatik Gönder/Al aralığı.
- HTTPS adresinden ya da yerel ağ klasöründen imzalı güncelleme (minisign imza denetimi).
- **Dört arayüz dili: Türkçe, İngilizce, Almanca ve İspanyolca.** Kurulumda seçilir,
  sonra *Dosya → Genel → Dil*'den istediğiniz an değiştirilir.

## Ekran görüntüleri

| Takvim (İngilizce) | Ana pencere (İngilizce) |
| --- | --- |
| ![Takvim](docs/screenshots/calendar-en.png) | ![İngilizce](docs/screenshots/mail-en.png) |
| **Almanca ayarlar** | **İspanyolca hesap sihirbazı** |
| ![Almanca](docs/screenshots/settings-de.png) | ![İspanyolca](docs/screenshots/wizard-es.png) |

## İndirme ve kurulum (Windows)

1. [Releases](../../releases) sayfasından `Rustlook_<sürüm>_x64-setup.exe` dosyasını indirin.
2. Çalıştırın. Kurulum önce dil sorar (English, Türkçe, Deutsch, Español) ve Rustlook'u geçerli
   kullanıcı için kurar; yönetici izni gerekmez.
3. Kurulum dosyası ticari bir sertifikayla imzalı olmadığı için Windows SmartScreen uyarı
   verebilir. Sürüme güveniyorsanız *Ek bilgi → Yine de çalıştır*'ı seçin.
4. Rustlook'u açıp ilk hesabınızı ekleyin ya da bir PST dosyası içe aktarın.

Gereksinimler: Windows 10 veya 11 (x64). WebView2 yoksa kurulum kendisi indirir.

### Gmail / Google Workspace
- **En kolayı:** Google hesabınızda iki adımlı doğrulamayı açın, bir *uygulama şifresi*
  oluşturun ve hesap sihirbazında onu kullanın.
- **Parolasız "Google ile oturum aç":** yayımlanan kurulumlarda gömülü bir Google OAuth istemcisi
  yoktur. [Google Cloud Console](https://console.cloud.google.com)'da *Desktop app* türünde bir
  OAuth istemcisi oluşturun (Gmail API'yi açın, kendinizi test kullanıcısı ekleyin), kimliğini ve
  sırrını *Dosya → Hesaplar → Google ile oturum açma* bölümüne yapıştırın. Kendi istemcinizi
  derlemeye de gömebilirsiniz ([docs/BUILDING.md](docs/BUILDING.md)).

## Kaynaktan derleme

Kısaca (Windows'ta, Rust ve Node.js 22 kuruluyken):

```powershell
git clone https://github.com/colakalii/rustlook.git
cd rustlook/apps/desktop
npm ci
npx tauri build
```

Kurulum dosyası `apps/desktop/src-tauri/target/release/bundle/nsis/` altına yazılır.
Linux'tan çapraz derleme, güncelleme imza anahtarları ve derleme ayarları
[docs/BUILDING.md](docs/BUILDING.md) dosyasında anlatılıyor.

Çekirdek testleri:

```bash
cargo test --workspace
```

## Mimari

```
apps/desktop/            Tauri 2 kabuğu (Rust) + React/TypeScript arayüz
  src/                   arayüz: şerit, klasör bölmesi, ileti listesi, okuma bölmesi, takvim, ayarlar
  src/i18n.ts            arayüz dilleri (Türkçe kaynak metinler → en/de/es tabloları)
  src-tauri/             pencere, bildirim alanı, güncelleme, veri klasörü taşıma, dil, köprü
crates/
  rustlook-core/          alan tipleri, tip güvenli kimlikler, hatalar, olay veri yolu, portlar
  mail-protocols/        IMAP, POP3, SMTP, Gmail OAuth, Microsoft Graph, EWS, toplantılar
  parser-engine/         MIME, karakter kümeleri, TNEF, iCalendar/vCard, PST içe aktarma, dışa aktarma
  storage-sync/          SQLite/SQLCipher depolama, şifreli blob deposu, kuyruk, yedekler
  search-engine/         tantivy tam metin dizini ve sorgu ayrıştırıcı
  rules-engine/          gelen ve giden posta için belirlenimci kural değerlendirme
  security-vault/        işletim sistemi kasası, anahtar yönetimi, S/MIME, OpenPGP, HTML temizleyici
  pim-core/              takvim (RRULE, iTIP), kişiler, görevler, notlar, anımsatıcılar
  ui-bridge/             arayüz çatısından bağımsız komut/olay köprüsü (bileşim kökü)
migrations/              SQL şema göçleri
```

Arayüz çekirdekle tek ve tip güvenli bir komut/olay köprüsünden konuşur; çekirdek arayüz
çatısına bağlı değildir. Sahte verili tarayıcı demosu `npm run build:demo` ile üretilir
(çıktı: `apps/desktop/dist-demo/index.html`, sonuna `?lang=en|tr|de|es` eklenebilir).

## Çeviriler

Arayüz metinleri Türkçe yazılıp `tx("…")` ile sarılır; İngilizce, Almanca ve İspanyolca
karşılıkları `apps/desktop/src/locales/` altındadır. Bir çeviriyi düzeltmek için oradaki satırı
değiştirin. Yeni dil eklemek için tablolara bir sütun, `src/i18n.ts` içindeki `LANGUAGES`
listesine dili, `src-tauri/src/language.rs` dosyasına kodu ve `tauri.conf.json`'a NSIS dil adını
ekleyin.

Bilinen sınır: Rust çekirdeğinden gelen bazı alt düzey hata iletileri hâlâ Türkçedir.

## Durum ve yol haritası

Rustlook günlük kullanımda, ama genç bir yazılım: önemli postalarınızın yedeğini alın.
Planlanan ya da yarım olanlar: Microsoft 365 / Exchange (Graph ve EWS motorları var, hesap
sihirbazında henüz yok), arayüzde S/MIME/PGP sertifika yönetimi, taslak eşitleme, yedekten geri
yükleme ekranı, macOS ve Linux paketleri.

## Katkı

Hata kayıtları ve pull request'ler memnuniyetle karşılanır. Pull request açmadan önce
`cargo test --workspace` ve (`apps/desktop` içinde) `npm run typecheck` çalıştırın.

## Teşekkürler

PST okuma, MIT lisanslı [`outlook-pst`](https://crates.io/crates/outlook-pst) kütüphanesini
([microsoft/outlook-pst-rs](https://github.com/microsoft/outlook-pst-rs)) kullanır. Diğer tüm
bağımlılıklar kendi lisanslarıyla `Cargo.lock` ve `apps/desktop/package-lock.json` içinde listelidir.

## Lisans

İsteğinize göre [MIT](LICENSE-MIT) ya da [Apache-2.0](LICENSE-APACHE) lisansıyla.
