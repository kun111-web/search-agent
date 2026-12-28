# Search Agent

[![test](https://github.com/kun111-web/search-agent/actions/workflows/test.yml/badge.svg)](https://github.com/kun111-web/search-agent/actions/workflows/test.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

[**v0.4.0-rc.1**](https://github.com/kun111-web/search-agent/releases/tag/v0.4.0-rc.1) is a release candidate. Search Agent watches one or two browser tabs, filters new items and saves a daily archive. The interface is in Chinese.

## Windows x64

- **[Download Setup.exe](https://github.com/kun111-web/search-agent/releases/download/v0.4.0-rc.1/Search-Agent-0.4.0-rc.1-Windows-x64-Setup.exe)** · Recommended for Windows 10 and 11 x64. Run it to install **Search Agent Rust** for your account. Setup can fetch Microsoft's WebView2 Runtime if it is missing.
- [Download Portable.exe](https://github.com/kun111-web/search-agent/releases/download/v0.4.0-rc.1/Search-Agent-0.4.0-rc.1-Windows-x64-Portable.exe) · Run without installing. Requires the WebView2 Runtime. It shares the installed application's Windows profile.

Both Windows downloads are unsigned. [The earlier Windows candidate](https://github.com/kun111-web/search-agent/releases/tag/v0.3.0-rc.2) remains available.

## macOS

- **[Download Universal 2.dmg](https://github.com/kun111-web/search-agent/releases/download/v0.4.0-rc.1/Search-Agent-0.4.0-rc.1-macOS-Universal.dmg)** · macOS 14 Sonoma or later on Apple Silicon and Intel. Open the disk image, drag **Search Agent** to **Applications**, eject the image and launch the copy in Applications.

The Mac app has an ad hoc signature. It has no Developer ID signature or Apple notarization. Gatekeeper can block the first launch. If you trust the source and have verified the checksum, follow [Apple's instructions for this app](https://support.apple.com/en-us/102445) in **System Settings → Privacy & Security**. Managed Macs may prevent this. Keep system protections enabled.

[SHA256SUMS.txt](https://github.com/kun111-web/search-agent/releases/download/v0.4.0-rc.1/SHA256SUMS.txt) lists all three downloads. Compare your file using `Get-FileHash -Algorithm SHA256` in PowerShell or `shasum -a 256` on macOS. GitHub's **Source code** archives are for developers.

## First collection

1. Open one or two pages in the built-in browser. Sign in there if necessary. Open **采集助手** from the toolbar, with `Ctrl+Shift+A` on Windows or `⌘⇧A` on Mac.
2. In **设置**, optionally enter a primary provider's base URL, model name, API key and format. The fallback has its own settings. New profiles have **no preset sites, provider addresses, models or keys**.
3. **测试连接** saves the form and sends test requests. Testing and filtering can incur charges. Review the destination before sending any page content. Without a configured provider the app can pass the original text through to the archive.
4. Select the tabs and start collection. Enter what to keep and start filtering separately. Each source retains its most recent 300 items for re-screening. The cumulative count includes older arrivals. The raw pool retains collected content and the archive contains the selected results.
5. Collapse the sidebar or use the floating orb to follow new results. Expand it to read, copy or mark results as read. Export a day or the whole archive as Markdown, CSV or JSON.

Each source retries independently. Use up to two default sites in **设置**. On reopening, saved web tabs take precedence. Website sessions belong to the built-in browser. They may expire, and some sites restrict embedded browsers.

On Mac, use `⌘,` for settings, `⌘L` for the address bar, `⌘T` for a new tab, `⌘W` to close a tab, `⌘⇧C` to collect the current page, `⌘P` for PDF export and `⌘⇧B` for the orb. The red close button hides the window or shows the orb while tasks are active. Minimize keeps the app running. Use the Dock or `⌘1` to reopen and `⌘Q` to quit. Monitoring requires the app to be running and the Mac to be awake. A site can stop updating when hidden.

## Model APIs

Choose the format independently for each provider. Supply the base path (for example, ending in `/v1`) or a complete endpoint. The client avoids duplicating the endpoint suffix.

| Format | Endpoint | Request | Result |
| --- | --- | --- | --- |
| Chat Completions | `/chat/completions` | `messages` | `choices[0].message.content` |
| Responses | `/responses` | `instructions` and `input` with `store: false` | `output_text` in the response or in its output items |

Each provider needs all three values before it can be used. The app caches filter decisions per model and retries the primary after a five-minute fallback cooldown. **导入 API 配置** previews settings from a trusted JSON file or the fixed data section of a legacy import script. It asks for confirmation and never runs the script. Importing or restoring settings does not initiate a connection test.

## Local data and recovery

| Purpose | Windows | macOS |
| --- | --- | --- |
| Settings, saved tabs, collection pool, decision cache and daily archives | `%APPDATA%\Search Agent Rust` | `~/Library/Application Support/Search Agent` |
| Verified backups | `%APPDATA%\Search Agent Rust Backups` | `~/Library/Application Support/Search Agent Backups` |
| Browser data | `%LOCALAPPDATA%\Search Agent Rust WebView2` | WebKit's persistent store for `com.searchagent.desktop` |
| Downloads | Your Downloads folder under `Search Agent Rust` | Your Downloads folder under `Search Agent` |
| Default installation | `%LOCALAPPDATA%\Programs\Search Agent Rust` | `/Applications/Search Agent.app` |

The two editions share the business data format. Back up before making changes. In **设置** you can open the data and backup folders, make a backup and select a verified snapshot to restore. Restore verifies the selected backup and saves another snapshot first. Browser sessions and downloaded documents are separate. The application does not search other computers for data. Reinstalling or repairing Windows preserves the Rust profile and leaves earlier Electron data alone.

Windows uses account-bound DPAPI. On Mac a Keychain key protects saved credentials with AES-256-GCM. Keychain access may require your consent. If access fails, the app does not save the new key in plaintext. A Windows DPAPI value on a Mac is preserved and needs a replacement key. Treat backups, configuration files and exported records as private.

## Build from source

Both platforms use the same repository, `main` and [Cargo version](Cargo.toml). Users of the downloads do not need Rust, Xcode, Visual Studio, Node.js, Electron or a virtual machine.

**Windows x64 developers** need stable Rust for x64 MSVC (1.90 or newer), Visual Studio C++ build tools, Windows SDK, WebView2 and NSIS 3. Allow access to Microsoft's signed WebView2 bootstrapper.

**Mac developers** need Xcode with the macOS 14 SDK or newer, command-line tools, Python 3.9 or newer and native stable Rust 1.90 or newer via rustup. Use a native terminal. The packager adds missing Rust standard libraries for `aarch64-apple-darwin` and `x86_64-apple-darwin`.

Clone the latest source on either system.

```sh
git clone https://github.com/kun111-web/search-agent.git
```

For this candidate, use the following clone command instead.

```sh
git clone --branch v0.4.0-rc.1 --single-branch https://github.com/kun111-web/search-agent.git
```

Build from that checkout on either system.

```sh
cd search-agent
cargo xtask dist
```

[The build command](xtask/src/main.rs) selects the host platform and checks the architecture. [Windows packaging](installer/build.ps1) writes the original file names under `dist/rust` and versioned copies under `dist/artifacts`. [Mac packaging](macos/build.py) links the native Swift host with the shared Rust library, writes `dist/macos/Search Agent.app` and creates a Universal 2 disk image in `dist/artifacts`.

For Windows development, `cargo run --locked --bin search-agent` starts the desktop application using the current account's profile. The existing `.\installer\build.ps1` packaging script also remains available.

## Verification

[Platform checks and known limits](docs/verification.md) · [Windows tests](https://github.com/kun111-web/search-agent/actions/workflows/test.yml) · [Manual Mac tests](https://github.com/kun111-web/search-agent/actions/workflows/macos.yml) · [Builds and two-chip tests](https://github.com/kun111-web/search-agent/actions/workflows/distribution.yml)

On Windows, use Python 3.11 or newer in a separate environment and install 7-Zip. Run the package check after the build.

```powershell
cargo test --locked -- --test-threads=1
python -m pip install -r tests/desktop/requirements.txt
python -B tests/package_verify.py
.\tests\desktop\run.ps1 -Scenarios flow
.\installer\build.ps1 -Qa
python -B tests/desktop/setup_ui.py
```

On Mac, use a graphical session. The native tests create an independent app, generated WebKit profile, temporary keychain, local pages and simulated model endpoints. Production launch checks run on disposable hosted Macs.

```sh
cargo test --locked --features macos-qa -- --test-threads=1
python3 -B macos/build.py --qa
python3 -B -u tests/macos/scenarios.py
python3 -B tests/macos/download.py
python3 -B tests/macos/package.py
```

## Code map

AppKit manages windows, menus and file dialogs on the main thread. Swift links the Rust library directly for the shared business logic. Remote tabs use separate WebKit controllers with isolated page probes. Only the built-in panels can reach application commands, with checks on the view, origin, frame, role and arguments.

- [Rust engine](desktop/engine), [storage](desktop/storage), [shared commands](desktop/commands.rs) and [embedded browser panels](src)
- [Windows entry point](desktop/main.rs), [WebView2](desktop/webview.rs) and [installer](installer)
- [Mac application](macos/Desktop.swift), [WebKit tabs](macos/Tab.swift) and [Rust bridge](desktop/macos.rs)
- [Regression tests](tests)

## License

[MIT](LICENSE)
