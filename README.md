<p align="center">
  <img src="apps/desktop/src-tauri/icons/128x128.png" width="96" alt="Rustlook logo">
</p>

<h1 align="center">Rustlook</h1>

<p align="center">
  A fast, local-first desktop email and calendar client written in Rust.<br>
  Classic desktop layout, compatible with Outlook PST files, your mail stored safely on your own disk.
</p>

<p align="center">
  <b>English</b> · <a href="README.tr.md">Türkçe</a>
</p>

---

![Rustlook main window](docs/screenshots/mail-en.png)

## Why Rustlook?

Rustlook started as a way to move away from PST files that kept getting corrupted. It imports
your existing Outlook PST files, keeps every message, attachment and calendar item in a
crash-safe, encrypted local database, talks to standard mail servers (IMAP, POP3, SMTP, Gmail),
and uses a classic desktop mail layout with a ribbon, folder pane and reading pane. It is built with Rust for the core and
[Tauri 2](https://tauri.app) + React for the interface, so the installer is around 10 MB and
the app starts in a moment.

> **Rustlook is an independent open-source project and is not affiliated with, endorsed by or
> sponsored by Microsoft Corporation.** Microsoft, Outlook and Microsoft 365 are trademarks of the
> Microsoft group of companies; they are mentioned only to describe file and service
> compatibility (for example PST import). Rustlook is not a copy of Outlook and contains no
> Microsoft code, icons or artwork.

## Features

### Mail
- **IMAP** with IDLE push, CONDSTORE/QRESYNC, newest-first initial sync and background backfill
  of older mail in batches of 1,000.
- **POP3** with pipelining, a UIDL ledger, "leave a copy on the server", optional
  "delete from server after N days" and "don't download mail older than" date filter.
- **SMTP** with its own streaming client; sent mail is filed into *Sent Items* (IMAP APPEND).
- **Sign in with Google** (OAuth 2.0 + PKCE, loopback redirect) for Gmail and Google Workspace,
  or app passwords for any provider. Presets for Gmail, Outlook.com, Yahoo, Yandex and iCloud.
- Folder management (create, rename, delete, drag-and-drop move), Favorites, Junk and Archive.
- Rich compose window with HTML signatures (paste from Word/Outlook/signature generators),
  inline images, attachments up to 25 MB and recipient autocomplete.
- **Imports Outlook's autocomplete list** (`Stream_Autocomplete_*.dat` and `.nk2`).
- Pop-out message windows, print, reply/reply all/forward, follow-up flags and reminders.
- **Rules** for incoming *and* outgoing mail: move, copy, flag, forward, auto-reply, notify;
  loop protection (RFC 3834) and first-match-wins semantics.
- **Full-text search** (tantivy) per account with `from:`, `to:`, `subject:`, `has:attachment`,
  `is:unread`, date ranges and accent/diacritic folding; scope: folder, mailbox or everything.
- **Daily statistics**: received, read, awaiting reply, newsletters, per account.
- Privacy: remote images are blocked until you allow them; HTML is sanitized with a
  zero-trust sanitizer (including scoped CSS).

### Calendar and meetings
- Week view with mini month, iCalendar/iTIP invitations (accept, tentative, decline),
  recurring events (RRULE/EXDATE) and reminders.
- One-click **Google Meet** (Google Calendar API) and **Microsoft Teams** (Microsoft Graph)
  meetings with invitations.

### Data safety
- SQLite (WAL) with a single-writer actor, crash recovery and **SQLCipher encryption**; message
  bodies live in an encrypted, content-addressed blob store.
- **Import of Outlook PST files** (mail, calendar, contacts, contact groups, tasks, notes) that is
  resumable if interrupted. The core also writes mbox/EML exports.
- **Encrypted automatic backups** (daily / every 3 days / weekly) with a retention count.
- Move the whole data store to another drive from *File → Data files*; the move is verified
  and rolled back on error.
- Passwords and tokens are kept in the operating system's credential store (Windows Credential
  Manager), never in the database.
- S/MIME and OpenPGP support in the security core.

### Desktop integration
- Ribbon, folder pane, reading pane (right/bottom/off) and status bar.
- Close to the notification area and keep receiving mail; automatic Send/Receive interval.
- Signed updates from an HTTPS endpoint or a local network share (minisign signature check).
- **Four interface languages: English, Turkish, German and Spanish.** Pick one in the installer
  and change it any time in *File → General → Language*.

## Screenshots

| Calendar | Turkish interface |
| --- | --- |
| ![Calendar](docs/screenshots/calendar-en.png) | ![Turkish](docs/screenshots/mail-tr.png) |
| **German settings** | **Spanish account wizard** |
| ![German](docs/screenshots/settings-de.png) | ![Spanish](docs/screenshots/wizard-es.png) |

## Download and install (Windows)

1. Go to the [Releases](../../releases) page and download `Rustlook_<version>_x64-setup.exe`.
2. Run it. The installer asks for a language (English, Türkçe, Deutsch, Español) and installs
   Rustlook for the current user; no administrator rights are needed.
3. Windows SmartScreen may warn because the installer is not code-signed with a commercial
   certificate. Choose *More info → Run anyway* if you trust the release.
4. Start Rustlook and add your first account, or import a PST file.

Requirements: Windows 10 or 11 (x64). WebView2 is installed automatically if missing.

### Gmail / Google Workspace
- **Easiest:** turn on 2-Step Verification in your Google account, create an *app password*
  and use it in the account wizard.
- **Password-less "Sign in with Google":** release builds do not ship a Google OAuth client.
  Create a *Desktop app* OAuth client in [Google Cloud Console](https://console.cloud.google.com)
  (enable the Gmail API, add yourself as a test user) and paste its ID and secret in
  *File → Accounts → Sign in with Google*. You can also embed your own client at build time
  (see [docs/BUILDING.md](docs/BUILDING.md)).

## Build from source

Short version (Windows, with Rust and Node.js 22 installed):

```powershell
git clone https://github.com/colakalii/rustlook.git
cd rustlook/apps/desktop
npm ci
npx tauri build
```

The installer is written to `apps/desktop/src-tauri/target/release/bundle/nsis/`.
Cross-compiling from Linux, updater signing keys and optional build-time settings are described
in [docs/BUILDING.md](docs/BUILDING.md).

Run the test suite of the core crates:

```bash
cargo test --workspace
```

## Architecture

```
apps/desktop/            Tauri 2 shell (Rust) + React/TypeScript interface
  src/                   UI: ribbon, folder pane, message list, reader, calendar, settings
  src/i18n.ts            interface languages (Turkish source strings → en/de/es tables)
  src-tauri/             window, tray, updater, data-folder relocation, language, bridge
crates/
  rustlook-core/          domain types, typed IDs, errors, event bus, ports
  mail-protocols/        IMAP, POP3, SMTP, Gmail OAuth, Microsoft Graph, EWS, meetings
  parser-engine/         MIME, charsets, TNEF, iCalendar/vCard, PST import, export
  storage-sync/          SQLite/SQLCipher storage, encrypted blob store, queue, backups
  search-engine/         tantivy full-text index and query parser
  rules-engine/          deterministic rule evaluation for incoming and outgoing mail
  security-vault/        OS keyring, key management, S/MIME, OpenPGP, HTML sanitizer
  pim-core/              calendar (RRULE, iTIP), contacts, tasks, notes, reminders
  ui-bridge/             framework-independent command/event bridge (composition root)
migrations/              SQL schema migrations
```

The UI talks to the core through a single typed command/event bridge, so the core does not
depend on the UI framework. A browser demo of the interface with fake data can be built with
`npm run build:demo` (output: `apps/desktop/dist-demo/index.html`, add `?lang=en|tr|de|es`).

## Translations

The interface is written with Turkish source strings wrapped in `tx("…")`; the English, German
and Spanish texts live in `apps/desktop/src/locales/`. To improve a translation, edit the
matching entry there. To add a language, add a column to the tables, the language to
`LANGUAGES` in `src/i18n.ts`, the code to `src-tauri/src/language.rs` and the NSIS language
name to `tauri.conf.json`.

Known limitation: some low-level error messages that come from the Rust core are still in
Turkish.

## Status and roadmap

Rustlook is used daily, but it is young software: keep backups of important mail.
Planned or partial: Microsoft 365 / Exchange (Graph and EWS engines exist but are not yet in the
account wizard), S/MIME/PGP certificate management in the UI, draft syncing, backup restore UI,
macOS and Linux packages.

## Contributing

Issues and pull requests are welcome. Please run `cargo test --workspace` and
`npm run typecheck` (in `apps/desktop`) before opening a pull request.

## Acknowledgements

PST reading uses the [`outlook-pst`](https://crates.io/crates/outlook-pst) crate
([microsoft/outlook-pst-rs](https://github.com/microsoft/outlook-pst-rs)), published under the
MIT license. All other dependencies are listed in `Cargo.lock` and `apps/desktop/package-lock.json`
with their own licenses.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
