# Search Agent

[![test](https://github.com/kun111-web/search-agent/actions/workflows/test.yml/badge.svg)](https://github.com/kun111-web/search-agent/actions/workflows/test.yml)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Search Agent watches up to two browser tabs, filters new items with a language model, and saves selected items in a daily archive. It runs on Windows x64 and has a Chinese interface. The Rust edition uses native Win32 windows and the shared Microsoft Edge WebView2 Runtime.

## Download

[Search Agent v0.3.0-rc.2 for Windows 10 and 11 x64](https://github.com/kun111-web/search-agent/releases/tag/v0.3.0-rc.2) is a release candidate.

| File | When to use it |
| --- | --- |
| `Search.Agent.Setup.exe` | Install for the current Windows user. The installer can download WebView2 from Microsoft if it is missing. |
| `Search.Agent.exe` | Run the same application without installing it. WebView2 must already be available. |
| `SHA256SUMS.txt` | Compare the download with `Get-FileHash -Algorithm SHA256` in PowerShell. |

Both executables are unsigned. The installer creates **Search Agent Rust** shortcuts. The standalone file and installed program share a profile under your Windows account. Neither requires Node.js.

The Rust edition leaves the old Electron installation and records in place. A new profile starts with an empty archive, no saved tabs and no configured providers. Sign in to websites again as needed. Reinstalling or repairing keeps your Rust settings.

## First collection

1. Open one or two sources. Open **采集助手** with `Ctrl+Shift+A`.
2. In **设置**, enter the API base URL, model name, key and format. Each provider needs all three values before it can be used. The fallback provider is optional.
3. Choose **测试连接** to check the providers. This sends requests and can incur charges. Review the provider before sending page content.
4. Choose the source tabs, describe what to keep and start collecting. You can collapse the sidebar or switch to the floating orb while collection continues.

Collection retries each source independently. Filter decisions are cached per model. After switching to the fallback, the app retries the primary provider after a five-minute cooldown. You can export the archive as Markdown, CSV or JSON.

## Model APIs

Choose the format separately for each provider. A base path ending in `/v1` or a complete endpoint works. The client avoids duplicating the endpoint suffix.

| Format | Endpoint | Request | Result |
| --- | --- | --- | --- |
| Chat Completions | `/chat/completions` | `messages` | `choices[0].message.content` |
| Responses | `/responses` | `instructions` and `input` with `store: false` | `output_text` in the response or in its output items |

**The public source and downloads contain no preset sites, provider addresses, model names or API keys.** You can import your own settings from a trusted file in **设置**. The app previews the provider and asks for confirmation. It only reads the data section of a legacy import script and never executes the script.

## Local data

| Folder | Contents |
| --- | --- |
| `%APPDATA%\Search Agent Rust` | Settings, saved tabs, collection pool, model cache and daily JSONL archives |
| `%APPDATA%\Search Agent Rust Backups` | Backups used for recovery |
| `%LOCALAPPDATA%\Search Agent Rust WebView2` | Browser profile, cookies and cache |
| `%LOCALAPPDATA%\Programs\Search Agent Rust` | Default installation directory |

Saved keys are protected with Windows DPAPI for the current account. Treat exported records and configuration files as private. Uninstalling keeps application data and backups.

## Build and test

Use Windows x64, Rust MSVC, Visual Studio C++ build tools, the Windows SDK and WebView2. Packaging also requires NSIS 3 and internet access for the signed Microsoft bootstrapper.

```powershell
cargo run --locked --bin search-agent
cargo test --locked -- --test-threads=1
.\installer\build.ps1
```

The build writes both executables to `dist\rust`. The standalone file matches the program inside the installer.

For additional checks, install 7-Zip and use Python 3.11 or later in a separate environment.

```powershell
python -m pip install -r tests/desktop/requirements.txt
python -B tests/package_verify.py
.\tests\desktop\run.ps1 -Scenarios flow
.\installer\build.ps1 -Qa
python -B tests/desktop/setup_ui.py
```

The package check uses an isolated registry and temporary directories for installation, repair and removal. The browser tests use a separate profile, local pages and simulated model endpoints. No live API credentials are required.

## Code map

- [Desktop entry point](desktop/main.rs) and [WebView2 integration](desktop/webview.rs)
- [Collection and filtering](desktop/engine) and [local storage](desktop/storage)
- [Browser and sidebar UI](src) and [installer](installer)
- [Regression tests](tests)

## License

[MIT](LICENSE)
