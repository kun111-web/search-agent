# Windows and macOS verification

See the [0.4.2 release](https://github.com/kun111-web/search-agent/releases/tag/v0.4.2) for the builds and the [screen guide](../README.md#screen-guide) for controls. The [troubleshooting table](../README.md#what-can-affect-results) covers site compatibility, background updates, filtering and file access. The tests use generated data, local HTTP servers and simulated model responses. Please review a service's privacy policy and pricing before using a real key.

## What the tests cover

Each result applies to the specific checks listed. Partial means that a separate user or hardware check is still open. The [required Windows checks](https://github.com/kun111-web/search-agent/actions/workflows/test.yml) run independently. The [distribution workflow](https://github.com/kun111-web/search-agent/actions/workflows/distribution.yml) builds on both platforms and calls the [native Mac tests](../.github/workflows/macos.yml) for each chip. It requires the full test suite and both image launches before generating checksums.

| Windows behavior | Mac implementation | How to reproduce | Result |
| --- | --- | --- | --- |
| Tab navigation, popups, search, zoom and home | AppKit menus, native WebKit tabs, composition guards and shared address parsing | Run `browser` and the [navigation tests](../desktop/navigation.rs). Follow a link, go back and forward, reload and close a popup. Verify the Settings command and input composition events. | Passed on loopback pages |
| Restore tabs, selected page, sign-in state and sidebar before up to two default sites | Persistent WebKit storage separate from the local controls | In `browser`, check a loopback cookie and local storage across relaunch. Close both saved tabs and reopen. | Passed on loopback pages |
| Toolbar, sidebar and orb have different command permissions | Navigation-locked documents, main-frame and origin checks, [role and argument validation](../desktop/macos.rs). Page probes run in a separate content world. | Run `browser`, `flow` and `strict_local_permissions_and_parameters`. Check the remote page, child frame, popup and rejected toolbar messages. | Passed |
| Collect a page during navigation and copy the full text | Document generations invalidate obsolete captures | Run `navigation`. Start a snapshot during a slow load, supersede another and compare a long document with its preview, clipboard, raw pool and archive. | Passed |
| Monitor two sources with independent queues | Shared Rust engine and DOM scripts, WebKit frame handles | In `flow`, compare timestamps and source text from two tabs, an open shadow root and nested frames across two origins. | Passed |
| Refresh, track changes, suppress duplicates and recover a single source | Isolated probe callbacks, bounded return after a redirect and source retirement | Run `redirect` and `refresh`. Check an SPA route change, active refresh, repeated content, stopping and reconnecting after a login redirect. | Passed |
| Keep collecting while the window is out of the way | Active-task activity assertion, WebKit scheduling policy and a floating panel | Run `flow`. Check new items from both sources after another tab becomes active, while minimized and in orb mode. | Passed |
| Start and stop filtering independently, re-screen the latest 300 items per source | Same [engine](../desktop/engine), separate cumulative counters, pool and archive | Run `flow`, [engine tests](../tests/engine_flow.rs) and the source queue tests. Check stale results and re-screen 600 of 623 incoming items. | Passed |
| Save, mask, clear, test and import two independent providers | The app previews trusted JSON or data from a legacy script after file selection. Only data is parsed. | Run `flow`, `storage` and [import tests](../tests/settings_import.rs). Cancel an import, accept a second and check for unexpected network requests. | Passed |
| Chat Completions and Responses with fallback, recovery and separate caches | Shared request, usage, retry, timeout and cache logic | Run the [loopback model tests](../tests/engine_http.rs) and `flow`. Simulate 503, rate limiting, invalid output and timeouts. | Passed with simulated services |
| Pass through originals without a provider, page and delete records, export one day or all | Common storage format, Mac save panel | Run `storage`, [archive tests](../tests/storage_compat.rs) and [recovery tests](../tests/storage_recovery.rs). Inspect Markdown, CSV and JSON and confirm destructive actions. | Passed |
| Protect secrets and preserve unreadable values | Keychain-protected AES-256-GCM, preservation of incompatible DPAPI data and no plaintext fallback | Run [Mac storage tests](../tests/storage_macos.rs) with a temporary keychain. Inspect settings, backups and exports after restart. | Passed with a temporary keychain |
| Single writer, backup verification, recovery before overwrite and crash recovery | File lock, atomic storage writes, protective snapshot and restore journal | Run `browser`, `storage`, `navigation` and the storage tests. Exercise competing launches, forced exit, tampering, symlinks, write failures and interrupted restore. | Passed for the tested storage and interruption cases |
| Show a floating unread list, copy and mark read, move, snap, resize and change font | Floating NSPanel, screen-aware layout and persisted preferences | Run `flow` and [orb tests](../tests/macos/OrbTests.swift). Check real panels and simulated multi-display arrangements. | Partial. Live cards, isolated copy, preferences and simulated layout passed. Physical display changes remain untested. |
| Export PDF and download authenticated attachments from a tab, menu or popup | Native WKDownload with the request context, document validation and a confirmation before opening | Run the [download fixture](../tests/macos/download.py). Inspect a cookie and referrer, POST, redirect, Blob, PDF, Office, duplicate names, wrong content, cancellation and shutdown. | Passed for the fixture. Choosing a default external viewer is a manual check. |
| Minimize, bring back the workbench and quit safely | Red close hides an idle window or shows the active orb. Dock activation restores the window. Command-Q flushes state and exits. | Run `browser`, `flow` and the [mounted image check](../tests/macos/package.py). | Passed for red close, minimize, reopen and the termination path |
| Installer, portable application and in-place repair | Universal 2 app copied from a disk image | Build with `cargo xtask dist` on each OS. Check the Windows payload and protected launches. On Mac use `lipo`, `otool` and `codesign`, then mount, copy, launch and quit twice. | Passed on the development builds. The [release notes](https://github.com/kun111-web/search-agent/releases/tag/v0.4.2) provide the tagged build results. |

The Windows [wizard test](../tests/desktop/setup_ui.py) uses the dedicated QA installer, a private registry location and disposable directories. It runs on a separate off-input desktop locally. On a GitHub-hosted Windows VM it can use that VM's own desktop. The [production check](../tests/package_verify.py) only runs the guarded verification mode.

## Reproduce the Mac checks

Follow the [build and test instructions](../README.md#verification). To select individual scenarios after building the separate QA app, run the following command from the checkout.

```sh
python3 -B -u tests/macos/scenarios.py browser flow storage navigation redirect refresh
```

The Apple Silicon job runs the native scenarios and checks the Intel-built disk image on one standard hosted Mac. If no machine was assigned, rerun the affected job. The distribution workflow first requests the Xcode 27 image on Apple Silicon. If capacity runs out, the second attempt requests macOS 26 and the third requests macOS 15. Each attempt checks the native CPU. A standalone [Mac test run](https://github.com/kun111-web/search-agent/actions/workflows/macos.yml) can exercise the QA app without the distribution build.

The [test-only host](../tests/macos/Scenario.swift) uses a temporary profile, a named WebKit store, an isolated pasteboard and deterministic responses for file and confirmation dialogs. The release has no test driver. The [package audit](../tests/macos/package.py) checks the contents, two Mach-O slices, dependencies, minimum OS, signature and absence of test or build paths. On a clean hosted Mac an external observer checks the running CPU type and waits for a normal application window after both local panels connect.

## Background activity

These are development measurements from a native Intel QA build. The link above the table points to the job that recorded them. That job passed `flow` and exposed a separate history navigation failure. The [browser recheck](https://github.com/kun111-web/search-agent/actions/runs/52352627530/job/161923920558) checks a complete document after every history change and a new request after reload. The [release notes](https://github.com/kun111-web/search-agent/releases/tag/v0.4.2) link the measurements for the tagged code on both chips.

[x86_64 · macOS 26.7.3](https://github.com/kun111-web/search-agent/actions/runs/52349810924/job/161914263789)

| State | Mean CPU | Peak CPU | Mean RSS (MiB) | Peak RSS (MiB) | Peak WebKit processes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Idle | 0.9% | 3% | 175.3 | 177.8 | 5 |
| Two sources | 7% | 13.1% | 214 | 214.5 | 6 |
| Both tabs hidden, sidebar collapsed | 3.2% | 14% | 236.6 | 236.8 | 7 |
| Minimized | 2.1% | 5.9% | 239.1 | 239.6 | 7 |
| Floating orb | 3.9% | 9.3% | 268.1 | 268.6 | 8 |

The [sampler](../tests/macos/driver_native.py) records six one-second observations per state on a disposable runner. CPU is the sum of process percentages, where one busy core is 100%. Memory is summed resident size in MiB. The sample includes the native QA application and WebKit processes created after the initial process list, including services reparented to the system. It can count shared pages more than once or include unrelated new WebKit services. The figures are a short comparison on local pages. They do not estimate battery life or guarantee that an arbitrary website keeps updating in the background.

## Remaining manual checks

- The input tests dispatch composition events in real views. Check a physical Chinese input method and shortcut conflicts on your own keyboard. Try dragging the orb between physical Retina and external displays while changing the Dock location.
- Check any real site's sign-in policy and your own provider before relying on it. Tests make no calls to paid model services. Monitoring pauses when the Mac sleeps.
- The minimum target is macOS 14 because the tab controller uses [WebKit’s inactive scheduling policy](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/UIProcess/API/Cocoa/WKPreferences.h#L72-L89). The [release notes](https://github.com/kun111-web/search-agent/releases/tag/v0.4.2) list the systems actually exercised. A deployment target alone cannot establish runtime coverage.
- The Mac release uses an ad hoc signature and has no Apple Developer ID signature or notarization. Download quarantine, managed-device policy and personal Keychain consent depend on the user's Mac. Keep Gatekeeper enabled and see [Apple's guidance](https://support.apple.com/en-us/102445).

## In-app updates

Run the Rust update tests and the native `flow` scenarios. The latter use a simulated newer release. They check the four visible fields, one automatic check at startup, manual checks, preference persistence and retention of unsaved edits. Reopening Settings and enabling automatic checks during a session must leave the next automatic check until the next launch. The desktop QA builds cannot install a release. The isolated Windows installer only updates an existing, older registered copy with `/UPDATE`. The portable path checks the new executable with a disposable profile before replacement. The Mac package test mounts the real image, rejects a wrong version and swaps and rolls back a disposable bundle.

For a release, build the tag, verify the three assets and checksum list, then use `python tools/sign_release.py --files <artifact-directory> --windows-record <verified-setup-json>` on the publisher's Windows account with pywin32 and cryptography installed. Append only the final HTML comment to the GitHub release body, on a line by itself. Check the published feed and all three files with the pinned public verifier. The signature binds the exact version, platform, file name and digest. OS signing and notarization remain separate.

The signing identity is account-protected outside the checkout. Keep it private. A new publisher can use `--initialize` once to create a separate identity before the first build and pin the resulting public key in `desktop/update-key.txt`. Existing installations require their original signer. A replacement identity needs a trusted transition or a manual upgrade.
