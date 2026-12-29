# Search Agent

[![Windows tests](https://github.com/kun111-web/search-agent/actions/workflows/test.yml/badge.svg)](https://github.com/kun111-web/search-agent/actions/workflows/test.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[**Release 0.4.2**](https://github.com/kun111-web/search-agent/releases/tag/v0.4.2)

Search Agent is a desktop browser for Windows and Mac. Open several tabs, pick **up to two pages to watch at once** and keep browsing while new items arrive. Read the originals, ask a model to filter them, or follow unread results in a floating window. Search Agent saves results by day on your computer.

The app has a **Chinese interface**. This guide pairs English instructions with the labels you will see on screen. You can collect and archive text without an API key.

[Quick start](#quick-start) · [Screen guide](#screen-guide) · [Shortcuts](#shortcuts) · [What can affect results](#what-can-affect-results) · [Data and backups](#data-and-backups) · [Build](#build-from-source)

## Windows x64

- **[Download the Windows installer](https://github.com/kun111-web/search-agent/releases/download/v0.4.2/Search-Agent-0.4.2-Windows-x64-Setup.exe)** · Recommended for Windows 10 or 11 x64. Run Setup to install **Search Agent Rust** for your account. Setup can download Microsoft's WebView2 Runtime if needed.
- [Download the portable app](https://github.com/kun111-web/search-agent/releases/download/v0.4.2/Search-Agent-0.4.2-Windows-x64-Portable.exe) · Run the EXE without installing. It requires WebView2 and uses the same local profile as the installed app. Back up your data before switching versions.

Both Windows executables are unsigned. Windows or your organization's security policy may warn you or prevent them from running.

## macOS

- **[Download the Mac disk image (Universal 2)](https://github.com/kun111-web/search-agent/releases/download/v0.4.2/Search-Agent-0.4.2-macOS-Universal.dmg)** · For Apple Silicon or Intel running macOS 14 Sonoma or later. Open the DMG, drag **Search Agent** to **Applications**, eject the disk image and launch the copy in Applications.

The Mac app has an **ad hoc signature**. It has no Developer ID signature or Apple notarization. Gatekeeper may block the first launch. If you trust the source and have verified the file, follow [Apple's instructions](https://support.apple.com/en-us/102445) for **System Settings → Privacy & Security → Open Anyway**. Managed Macs may restrict this option. Keep system protections enabled.

[Download SHA256SUMS.txt](https://github.com/kun111-web/search-agent/releases/download/v0.4.2/SHA256SUMS.txt) to verify any of these three files. Compare the matching line with the output of `Get-FileHash -Algorithm SHA256 <file>` in PowerShell or `shasum -a 256 <file>` on Mac. GitHub's **Source code** archives are for developers.

## Upgrading from 0.4.0

On each computer, open **Settings → Data and backups → Back up now (立即备份)** and quit Search Agent. Install this version once using the links above. Run Setup over the installed Windows copy, replace the portable EXE if you use the portable build, or replace the Mac app in Applications. Keep the same OS account and local profile. You can leave a saved key blank if the address stays the same.

Starting with 0.4.2, the app automatically checks the public GitHub release feed once at startup. It downloads the matching package in the background and verifies the publisher's Ed25519 signature on the checksum list and the file's SHA-256. Click **Restart to update (重启更新)** in the tab strip or Settings and confirm when ready. This stops active collection and filtering. No browser visit is required. Save edits first and keep the app in a writable location.

There are no periodic checks while the app is running. Changing the automatic check setting takes effect at the next launch. **Check for updates (检查更新)** still checks and downloads on demand. The updater uses an anonymous HTTPS client separate from your browsing session. It sends no provider keys, watched addresses or collected content. Access to GitHub and its release asset host is required. If verification fails, the app keeps the current installation.

## Quick start

Suppose you want to follow two project announcement pages and keep only changes that affect an upgrade.

1. Open both pages in the built-in browser. Sign in there if needed.
2. Choose **Collector (采集助手) → Workbench (工作台)**. Check the two tabs and click **Start collection (开始采集)**. The first section shows recent text and the collection log.
3. To save the originals without a model, leave the provider settings empty and click **Start filtering (开始筛选)**. To filter by meaning, [configure a provider](#model-apis) first and enter a request such as *Keep release dates and breaking changes. Skip promotional posts.* Then start filtering.
4. Check **Agent output (Agent 输出)** for results. Open **Database (数据库)** and expand today's date to read the saved items or export them.
5. Use **Stop collection (停止采集)** to stop watching pages and **Stop filtering (停止筛选)** to stop processing items. Each has its own control.

> **Privacy and cost.** Collection itself does not call a model. With a model configured, filtering sends your instructions and collected text to the selected service. A fallback service may receive the same data. Filtering and connection tests can cost money. Check both destinations before using private pages.

## Screen guide

### Browser and toolbar

The main window contains a tab strip, an address and search bar, and the current page. Use **+** to open a tab. The toolbar provides back, forward, reload, home and three actions.

| Control | What it does |
| --- | --- |
| **Capture (采集)** | Take a one-time snapshot of the active page. Expand **Current page excerpt (当前页摘录)** to inspect the title, text and links. **Copy body (复制正文)** copies the text. |
| **Collector (采集助手)** | Open or collapse the sidebar. It contains **Workbench**, **Database** and **Settings**. Collapsing it gives the page more space while active jobs continue. |
| **Files (文件)** | Work with the current PDF, save a web page as a PDF or open the download folder. For a particular attachment, use the link's context menu or the website's own download button. |

The browser remembers open web tabs, the selected tab and the sidebar. When there are no saved web tabs, it opens up to two default sites from Settings. A fresh profile has no default sites.

### Workbench

**Collection** follows changes in the selected web pages, tracks their sources and removes duplicates. New-tab screens and local files are excluded. Leave the selection empty to use the current page. To change sources, stop collection, pick the new tabs and start again. Keep the source tabs open. Switching to another tab is fine.

**Agent output** shows the items that match your request. Review titles, summaries and match details by source, then use **Copy results (复制结果)**. Edit the request and click **Start filtering** again to re-screen recent items.

| Number on screen | What it counts |
| --- | --- |
| Collected | Items seen during this run. The count can exceed 300 per source. |
| Available for re-screening | The newest 300 items from each source in the current run, up to 600 in total. |
| Archived | Results saved by day. With no usable provider, the original text passes through. |

### Database

Expand a date to browse saved results in pages. Each record can include a title, summary, original text, time, source and the instruction used to select it. Compare generated summaries with the originals before relying on them.

- **Export (导出)** saves one day. **Export all (导出全部)** saves the whole archive. Choose Markdown for reading, CSV for a spreadsheet or JSON for further processing.
- Delete an individual record or a whole day after confirmation. **Clear all (清空全部)** also removes the raw collection pool and cached filter decisions. Make a backup first.

### Settings

Open **Settings (设置)** in the sidebar for the four primary model fields. Expand **Advanced settings (高级设置)** to configure a fallback, clear keys, import settings, change the defaults below or clear the filter cache. **Data and backups (数据与备份)** and update controls are below the save buttons.

| Setting | Effect |
| --- | --- |
| Default sites | Save up to two web addresses with optional short names. Matching pages can be preselected when the app starts. |
| Collection duration | Set a time limit in minutes. The default of `0` keeps collecting until stopped. |
| Refresh after inactivity | The default threshold is 45 seconds. Live feeds can wait three times as long. The app may click a refresh control or reload the page. Set `0` to turn this off. |
| Filter batch size | Send 1–32 items per batch, 8 by default. Larger batches can reduce request counts but take longer to return. |

### Floating orb

Click **Shrink to orb (缩为悬浮球)** to keep an eye on results while using another app. Drag the orb toward a screen edge. The indicators show collection and model status, and the badge counts unread results.

- Click the **arrow** to expand the cards. Copy one item, selected text or all messages. Use **A－ / A＋** to change the text size and drag the corner to resize the panel.
- **Mark read (已读)** clears the unread list. Saved records stay in the database.
- Click the **orb itself** to return to the main window. Collapsing the cards leaves collection running.

### Shortcuts

| Action | Windows | Mac |
| --- | --- | --- |
| Focus address bar | `Ctrl+L` | `⌘L` |
| New tab / close tab | `Ctrl+T` / `Ctrl+W` | `⌘T` / `⌘W` |
| Reload / force reload | `Ctrl+R` / `Ctrl+Shift+R` | `⌘R` / `⌘⇧R` |
| Show the collector | `Ctrl+Shift+A` | `⌘⇧A` (toggle) |
| Capture the active page | `Ctrl+Shift+C` | `⌘⇧C` |
| Switch to the orb | `Ctrl+Shift+M` | `⌘⇧B` |

On Mac, use `⌘,` for Settings, `⌘P` for PDF export and `⌘⇧J` for the download folder. The red close button hides an idle window or shows the orb during active work. Minimizing leaves the app running. Click the Dock icon or use `⌘1` to return. Use `⌘Q` to quit.

## Model APIs

In **Settings**, choose the **API format (接口方式)**, then enter the **address (接口地址)**, **API Key** and **model name (模型)**. Click **Save (保存)**. Changing an address requires re-entering or explicitly clearing its saved key. The primary and fallback can use different formats. All addresses, names and keys start empty. Enter a base path such as one ending in `/v1` or the full endpoint. The client avoids adding the same suffix twice.

| Format | Endpoint | Request | Result |
| --- | --- | --- | --- |
| Chat Completions | `/chat/completions` | `messages` | `choices[0].message.content` |
| Responses | `/responses` | `instructions` and `input` with `store: false` | `output_text` in the response or in its output items |

- **Save (保存)** stores the settings. Leaving a key field blank keeps an existing key. Under **Advanced settings**, use the corresponding clear-key checkbox to remove it when saving.
- **Test connection (测试连接)** saves the form and sends test requests. A provider needs a URL, model and key. If the primary service fails, the client can use the fallback and try the primary again after a five-minute cooldown.
- **Import API settings (导入 API 配置)** previews data from a trusted JSON file or the fixed data section of a legacy script. The app asks for confirmation and never executes the script. Import and restore do not automatically test a connection.
- **Clear filter cache (清空筛选缓存)** makes later filtering request new decisions. Cached results can save calls when the request, model and item match. Clear the cache if you change services but reuse a model name.

## What can affect results

| Symptom | What to check |
| --- | --- |
| A tab is open but no new items appear | Check that it is selected and signed in. Some sites block embedded sign-in, change their layout, load content only on scroll or pause updates in hidden tabs. Verify the page is actually changing. |
| Monitoring pauses in the background | Keep the computer awake and the app running. Browser scheduling, site behavior and power settings can affect delivery. Closing a source tab ends monitoring for that source. |
| Original text appears instead of a summary | Check that filtering has started and at least one provider has a complete configuration. Check the endpoint format, key, model availability, network and rate limits. |
| Results arrive slowly or look incomplete | Inspect the collection log and filtering status separately. Smaller batches may respond sooner. Slow services, timeouts and retries can let new items arrive faster than the filter can process them. The live queue keeps up to 200 pending items per source. Re-screen recent items if needed. |
| The wrong file is offered or a download fails | Return to the signed-in tab. Use the original attachment link when a viewer hides the URL or there are several attachments. Encrypted Office files are unsupported. File permissions, free disk space and the default viewer also matter. |
| A key is unavailable after migration | Windows and Mac protect credentials differently. Re-enter the provider key on the destination system. Allow Keychain access only if you trust the application. |

The [verification guide](docs/verification.md) and [release notes](https://github.com/kun111-web/search-agent/releases/tag/v0.4.2) describe tested systems and remaining manual checks. Tests use local pages and simulated providers. Real accounts, physical multi-display setups, Chinese input methods and first-launch permissions can behave differently.

## Data and backups

| Purpose | Windows | macOS |
| --- | --- | --- |
| Settings, saved tabs, collection pool, decision cache and daily archives | `%APPDATA%\Search Agent Rust` | `~/Library/Application Support/Search Agent` |
| Verified backups | `%APPDATA%\Search Agent Rust Backups` | `~/Library/Application Support/Search Agent Backups` |
| Browser data | `%LOCALAPPDATA%\Search Agent Rust WebView2` | WebKit's persistent store for `com.searchagent.desktop` |
| Downloads | Your Downloads folder under `Search Agent Rust` | Your Downloads folder under `Search Agent` |
| Default installation | `%LOCALAPPDATA%\Programs\Search Agent Rust` | `/Applications/Search Agent.app` |

In **Settings → Data and backups**, open the data folders, review a migration report or choose **Back up now (立即备份)**. To restore, select a snapshot and choose **Restore from backup (从备份恢复)**. The app verifies the snapshot, makes a protective backup and restarts after restoring. Website sessions and downloaded files are separate. Back up before an upgrade and sign in again if needed.

Both platforms share the business data format. Windows uses account-bound DPAPI. A Mac Keychain key protects saved credentials with AES-256-GCM. If Keychain access fails, the app does not fall back to saving the key in plaintext. Unreadable Windows DPAPI values are preserved on Mac. Keep backups, configuration files and exports private. Windows repair preserves the Rust profile and leaves earlier Electron data alone.

## Build from source

Both platforms use the same repository, `main` and [Cargo version](Cargo.toml). Users of the downloads do not need Rust, Xcode, Visual Studio, Node.js, Electron or a virtual machine.

**Windows x64 developers** need stable Rust for x64 MSVC (1.90 or newer), Visual Studio C++ build tools, Windows SDK, WebView2 and NSIS 3. Allow access to Microsoft's signed WebView2 bootstrapper.

**Mac developers** need Xcode with the macOS 14 SDK or newer, command-line tools, Python 3.9 or newer and native stable Rust 1.90 or newer via rustup. Use a native terminal. The packager adds missing Rust standard libraries for `aarch64-apple-darwin` and `x86_64-apple-darwin`.

Clone the latest source on either system.

```sh
git clone https://github.com/kun111-web/search-agent.git
```

To build the published release, clone its tag.

```sh
git clone --branch v0.4.2 --single-branch https://github.com/kun111-web/search-agent.git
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
