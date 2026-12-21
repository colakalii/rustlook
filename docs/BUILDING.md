# Building Rustlook

Rustlook is a Cargo workspace (the core crates under `crates/`) plus a Tauri 2 desktop shell in
`apps/desktop/src-tauri`, which is built separately because it needs WebView2 (Windows) or
webkit2gtk (Linux). The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1).

## Core crates and tests

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

## Interface only (browser demo)

```bash
cd apps/desktop
npm ci
npm run build:demo          # dist-demo/index.html, fake data, no Rust needed
npm run typecheck
```

Open `dist-demo/index.html?lang=en` (or `tr`, `de`, `es`). Hashes such as `#open`, `#calendar`,
`#wizard` or `#settings-general` jump to a screen.

## Windows installer on Windows

Install Rust (MSVC toolchain), Node.js 22 and the WebView2 runtime, then:

```powershell
cd apps/desktop
npm ci
npx tauri build
```

The NSIS installer is written to `apps/desktop/src-tauri/target/release/bundle/nsis/`.

## Windows installer from Linux (cross-compile)

Ubuntu 24.04 packages: `mingw-w64`, `nsis`, `clang`, `lld`, `cmake`, `nasm`,
`libayatana-appindicator3-dev`, plus Node.js 22 and `rustup target add x86_64-pc-windows-gnu`.

```bash
cd apps/desktop && npm ci
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix \
       CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++-posix \
       AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar \
       CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc-posix
npx tauri build --runner cargo --target x86_64-pc-windows-gnu --bundles nsis
```

Output: `apps/desktop/src-tauri/target/x86_64-pc-windows-gnu/release/bundle/nsis/Rustlook_<version>_x64-setup.exe`.

## Update signing

`tauri.conf.json` has `createUpdaterArtifacts: true`, so the build signs the installer for the
built-in updater and needs a minisign key:

```bash
export TAURI_SIGNING_PRIVATE_KEY="$(cat path/to/your.key)" TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
```

The public key in `tauri.conf.json` (`plugins.updater.pubkey`) belongs to the official releases.
For your own builds either generate a key pair with `npx tauri signer generate` and replace the
public key, or set `bundle.createUpdaterArtifacts` to `false`. Never commit a private key.

## Optional build-time settings

| Variable | Purpose |
| --- | --- |
| `RUSTLOOK_GOOGLE_CLIENT_ID`, `RUSTLOOK_GOOGLE_CLIENT_SECRET` | Embed a Google OAuth *Desktop app* client so “Sign in with Google” works without setup. Use your own Cloud project. |
| `RUSTLOOK_MS_CLIENT_ID` | Embed a Microsoft Entra application ID for Teams meetings. |

Without them, users enter their own client in *File → Accounts*.

## Notes

- The bundle identifier is `com.rustlook.desktop`. Versions up to 0.4.x used
  `com.outlookrust.desktop`; on first start `src-tauri/src/legacy_dirs.rs` moves those folders
  (data, settings, WebView data) to the new name. A few internal storage constants keep the old
  working name on purpose (keyring service `outlookrust`, blob-key salt) because changing them
  would make existing data unreadable.
- Installer languages are English, Turkish, German and Spanish. The chosen language is written to
  `HKCU\Software\Rustlook\InstallerLanguage` by `src-tauri/windows/hooks.nsh` and adopted by the
  app on its next start.
- The logo source is `apps/desktop/src/assets/logo.svg`; icons are generated with
  `npx tauri icon <1024px png>`.
