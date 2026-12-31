# apps/ime — native Windows frontend

M8 final implementation of a standalone TSF frontend. It registers independently and includes composition, Direct2D/DirectWrite candidates, persistent LIM1/MessagePack IPC, partial selection, punctuation, Windows/language-bar integration, UILess/UIA, session isolation, InputPane avoidance, diagnostics, vertical candidates, versioned packaging and reversible upgrades.

## Build and test

Prerequisites: Visual Studio 2022 with MSVC x64, the Windows SDK, and PowerShell 7 (`pwsh`). No third-party C++ library is required.

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/build.ps1
```

The script locates VS2022 with `vswhere`, configures the `Visual Studio 17 2022` x64 generator, invokes MSBuild, then runs CTest. Output is `apps/ime/build/Release/LlmIme.dll` (ignored by git).

The ten tests do not register the IME, inject keystrokes, show a candidate window, open a browser, launch a backend, create a certificate, apply a real-pipe ACL, or connect to the running Node service:

- `llm_ime_foundation_smoke`: DLL exports, COM/QI, display attributes, and persistent line-JSON compatibility.
- `llm_ime_core_tests`: input state, camelCase gate (M33 `camelCaseEnglish`), partial selection, all page-key groups, punctuation and commit history, local symbol-name/number dictionaries, Microsoft-style u/v stroke, split, mixed, category, number/date/time/formula and encoding paths, stale-generation rejection, JSON/settings parsing, temporary-hive registration, and worker exchanges.
- `llm_ime_composition_tests`: in-memory TSF composition, caret reads, commit/cancel, host termination, and atomic partial-prefix/remaining-composition transitions.
- `llm_ime_candidate_window_tests`: wrapped and vertical layouts, large-font single-line page indicators, bounded scrolling viewports, repeat-`ShowAt` caching, mouse selection and page navigation, negative-origin monitors, edge flipping, DPI geometry, loopback HTTP settings, and real hidden Direct2D/DirectWrite rendering.
- `llm_ime_protocol_stress_tests`: MessagePack/frame round trips, packed candidates, one-connection partial/final commit sequences, disconnect recovery, and 30-generation active-cancellation stress with queue/round-trip metrics.
- `llm_ime_product_tests`: dynamic discovery URLs, language-bar state, launch-config parsing and pipe normalization, isolated pipe success/failure diagnostics, bounded log rollover and redaction, a settings POST, and two independent watchers observing the same atomic settings update.
- `llm_ime_compatibility_tests`: UILess metadata/interactions, UIA navigation/properties/selection, InputPane geometry, isolated ACL backup/restore and privilege errors, MiniDump creation, and log redaction.
- `llm_ime_stability_tests`: 1000 sequential candidate round trips with scheduled reconnects, repeated worker lifecycle, and process handle/private-memory leak checks.
- `llm_ime_upgrade_matrix`: isolated fresh install, upgrade, rollback, reinstall, uninstall and repeated uninstall with DLL hashes, registry/profile state and settings/user-word preservation.
- `llm_ime_install_scripts`: PowerShell syntax, dry-run non-mutation, versioned backup/rollback metadata, signing/ACL dry runs, and installer-owned versus user-owned launch-config cleanup.

## M4 transport, cancellation, and metrics

- Requests default to `LIM1` + 4-byte big-endian payload length + MessagePack. The frontend encodes/decodes the protocol types without a third-party dependency and requests packed candidates with `page=1,pageSize=512` for local paging.
- Packed `cand` rows use the backend `word + 0x1f + consumedkeys + 0x1e` format. Structured arrays, numeric metadata, `punctStyle`, and error maps are also supported. The same generation/raw-key/session checks apply to JSON and binary responses.
- Line-delimited JSON remains a compatibility fallback for candidate/session requests. Transport disconnects do not masquerade as an old JSON server: the binary connection is closed and the next request reconnects in binary mode. Commit requests are never blindly replayed after an uncertain outcome.
- A worker-owned overlapped pipe stays connected across requests. New candidate generations cancel only stale candidate I/O, never an in-flight commit. Cancellation closes the old transport; the following request establishes a fresh connection. Stop cancels all outstanding I/O before joining the worker.
- Every result carries queue and round-trip microseconds. Aggregate metrics include completed/cancelled counts, maximum/total queue time, total round-trip time, connects, and explicit cancellations.
- The stress mock starts one delayed request and then submits 29 newer generations. Only generation 30 may update the candidate model; cancelled/error results cannot switch the window offline or replace the current frame.

## M5 partial, paging, and punctuation

- Candidates are accepted when `1 <= consumedkeys <= rawKeys.size()` and deduplicated by `(word, consumedkeys)`, so partial and full forms can coexist.
- Partial selection commits the prefix through `commit {new:false,update:true}`, ends the old composition, and starts a new composition containing the remaining raw keys in the same read/write edit session. The next candidates are requested only after the prefix commit is queued. Final selection uses `new:true`.
- Document text and learning text are separate. Punctuation is never included in backend learning. Mouse and keyboard selection share the same decision path.
- PageUp/PageDown, `-`/`=`, comma/period, and `[`/`]` are independently controlled by backend `settings.pageKeys`. The inline previous/next buttons beside the page indicator perform local paging regardless of keyboard-key switches and never issue a model request.
- Chinese punctuation uses full-width comma/period/brackets and paired Chinese quotes. Semantic mappings `\`, `^`, and `_` produce `、`, `……`, and `——`. Non-Chinese symbols including `/`, `|`, backtick, `~`, `@ # $ % & * - + =` remain ASCII in full mode. Half mode emits the original ASCII. Auto mode uses the latest committed ASCII letter/digit context.
- Empty-state digits are committed literally and tracked in local commit history. A period immediately after a digit is ASCII even in full mode, preserving `3.14`; a comma after a digit remains full-width.
- With an active composition and a full-coverage highlighted candidate, punctuation commits that candidate followed by the punctuation. With no usable full candidate it preserves raw input followed by punctuation; a partial candidate is not allowed to discard its remaining keys.
- When a new key is still loading and the previous candidate window stays visible, Space and digits wait up to 250 ms for the pending result, drain it on the TSF thread, and re-decide; a timed-out, offline, or empty state keeps the raw-key commit fallback.
- The Shift preserved key toggles Chinese/ASCII mode only for a lone Shift press. Shift held for another key (for example `?`) keeps the mode unchanged; Ctrl/Alt/Win combinations pass through.

## Local symbol variants and u/v input

- Normal pinyin candidates also merge exact number-name and symbol-name variants locally. Number names insert Chinese, circled, Roman, Arabic, and full-width forms at fixed middle positions (for example `以 已 一 乙 ① Ⅰ 易 1 亿 １ 仪`); symbol names such as `cheng` insert `×` from the third position onward. Backend duplicates are suppressed and injected entries have empty learning text. The merge is enabled by default and can be disabled through the `MergeInlineSymbolCandidates` parameter without changing the backend.
- `u` shows one non-selectable help line matching Microsoft Pinyin; `uu` narrows it to symbol categories. Stroke sequences use `h/s/p/n/z/d` (`uhsh → 扌`, `uspnp → 少`); component pinyin supports `uyuxia → 雫`, `uyouyouyouyou → 叕`, and `usen → 森`, and `ushuishuishui → 淼`; mixed patterns include `ulouphpn → 数` and `upnyun → 会`. `uu` + `dw/xh/ts/bd/sx/jh/zm` selects unit, ordinal, special, punctuation, math, geometry, or letter/Bopomofo symbols. The bundled stroke/split dictionary is intentionally finite but the parser and data table are extensible.
- `v` shows one number/date/time/formula help line and reads time in Chinese (`v12:34 → 十二时三十四分`). It converts numbers to colloquial/financial Chinese, Roman, amount, and readable forms, with circled/full-width extras; supports one/two-dot dates and short years, `hh:mm[:ss]`, safe arithmetic with `+ - * / ^ ( )`, `sin/cos/tan/sqrt/abs/exp/log` and factorial, plus `UC` Unicode and `GB` GB18030 decoding. Five-digit years are rejected as dates.
- Local candidates are generated synchronously in [symbol_table.cpp](src/symbol_table.cpp) and never call the LLM or learning commits. `u`/`v` are reserved only when they are the first key of an empty composition; normal pinyin such as `wu` and `lv` is unaffected. Esc cancels, Backspace edits or leaves the mode, and the existing candidate window, paging, selection, and composition paths are reused.

## Candidate rendering and positioning

- DirectWrite performs text measurement, shaping, and Chinese font fallback. Direct2D draws ClearType text, rounded background/border, selected/hover highlights, loading/offline text, and previous/next page controls. Page controls use the first row's right edge; footer text is measured with its own format and never wraps. Width is capped at half the current monitor width and row height is `1.25 × font size`; candidates and over-wide items wrap without ellipsis. Excess height uses a scrollable viewport with offset-aware hit testing and UIA bounds. Repeated `ShowAt` calls skip unchanged placement and region updates, and already-visible windows are not shown again. When a new key enters loading without fresh candidates, an already-visible window keeps its previous content and geometry instead of collapsing to the loading indicator; fresh/offline results update it once. Vertical layout remains optional.
- The popup uses `WS_EX_NOACTIVATE`. Mouse move updates hover; mouse up returns an absolute candidate index or page action without activating the popup or directly writing the document.
- `ITfContextView::GetTextExt` reads composition/caret geometry in a synchronous read-only edit session. Owner comes from `GetWnd`, with `GetFocus`/foreground-window fallback. `ITfTextLayoutSink` posts deferred repositioning to avoid nested edit sessions.
- Monitor work areas control clamping, below/above flipping, negative-origin monitors, and unusually small-window limits. DPI comes from `GetDpiForWindow` and `WM_DPICHANGED`; the DLL never changes process DPI awareness.
- Show/hide/content changes emit `EVENT_OBJECT_IME_SHOW/HIDE/CHANGE`. Empty responses, commit, cancel, focus changes, and keyboard close hide the window.

## M8 release, migration, and product completion

- `package-ime.ps1` creates a versioned 7z-zstandard package containing the DLL, installer/rollback/signature/ACL scripts, icon, manifest, checksums and release/migration/stability docs. `verify-package.ps1` rechecks versions, file hashes and Authenticode status. Artifacts stay under ignored `apps/ime/dist/`.
- The isolated upgrade matrix exercises fresh install, old-to-new upgrade, rollback to the old DLL, reinstall, uninstall and repeated uninstall while preserving settings and user-word files. No system registration is performed by the test.
- `docs/ime-stability.md` defines real-model long-run sampling and WinDbg analysis. Isolated tests already cover 1000 sequential requests, reconnects and worker resource cleanup.
- Vertical candidates are available from the language-bar menu and `LLM_IME_CANDIDATE_LAYOUT=vertical`; the choice is process-local and does not change backend settings. Windows Search integration remains an evaluated but unregistered future option.

## M7 compatibility, accessibility, and release preparation

- UILess implements `ITfCandidateListUIElement`, `ITfCandidateListUIElementBehavior`, and `ITfIntegratableCandidateListUIElement`, including page arrays, absolute selection, host navigation, numeric selection, Finalize/Abort, and raw finalization. The Direct2D popup is always the default presentation: host `host_draws` never hides it, avoiding blank candidates in Chromium hosts that do not render third-party UIElements.
- The raw UIA tree exposes `IME_Candidate_Window` and `IME_Candidate_Item_<index>`, List/ListItem types, runtime IDs, Selection/SelectionItem, and selection/structure events. Hidden tests cover `WM_GETOBJECT` and provider calls without Narrator.
- `TKBLT_OPTIMIZED` is returned for touch layout; visible `IPTip_Main_Window` space is removed from candidate placement. Hardware verification remains pending.
- Runtime data defaults to `%LOCALAPPDATA%\llm-ime\sessions\<SessionId>` and pipes default to `\\.\pipe\llm_ime_s<SessionId>`. Bare custom pipe names are normalized by both frontend and backend. Backend child environments are isolated without changing the default `llm_ime` pipe. Launch-config values baked with the install-time session id are retargeted to the caller's current logon session by both the frontend launcher and `start-backend-hidden.vbs`; custom pipe/data-directory values pass through unchanged.
- `security_utils` supports SDDL backup/restore and `D:(A;;GA;;;WD)S:(ML;;NW;;;LW)`. `pipe-security.ps1` applies it only on explicit elevated user action; backend recreation resets ACL. Ordinary DACL restore is tested, while low-label and AppContainer access require an admin/UWP test.
- Backend logs are metadata-only. `diagnostics/frontend.log` rolls to one 256 KiB `frontend.log.1` file and records pipe paths/results, numeric errors, launch HRESULTs, candidate counts, candidate show/UI mode/caret/Create/ShowAt results, and configuration-call HRESULTs without raw keys, candidate/commit text, backend session IDs, or backend error messages. Crash dumps require `LLM_IME_CRASH_DUMP=1`, use `MiniDumpNormal`, and remain sensitive local artifacts.
- `sign-ime.ps1` prepares SHA-256/timestamp signing and an optional isolated self-signed certificate. `rollback.ps1` restores versioned backup state. `build.ps1 -Architecture x86|ARM64 -SkipTests` configures separate output directories; only x64 is built and tested here.

See [docs/ime-compatibility.md](../../docs/ime-compatibility.md) for user-side UWP, ACL, Narrator, signing, rollback, and architecture steps.

## M6 Windows and product integration

- `ITfFnConfigure::Show` and `ITfFunctionProvider` open the existing Web admin from `%LOCALAPPDATA%/llm-ime/runtime/server.json` (or `LLM_IME_DATA_DIR`), preserving dynamic ports and appending `/admin`. Direct COM/QI and activated single-sink provider paths are present. Registration includes localized display-name metadata, a valid zero-based profile icon index, and cleanup of the legacy TIP-root `Enable` value as best-effort Windows 11 Settings compatibility measures; appearance of the Settings Options button still requires desktop verification.
- The language-bar button implements `ITfLangBarItemButton`, `ITfSource`, and `ITfLangBarItemSink` with the required `GUID_LBI_INPUTMODE`. It is added only while the TIP is active, removed on deactivation, and does not request `TF_LBI_STYLE_SHOWNINTRAY`, so it leaves no persistent notification-area icon. Its main text is simply **中** or **英** according to ASCII mode; `GetIcon` returns a state-specific GDI-rendered glyph icon, and `UpdateLanguageBar` explicitly requests icon refresh after toggles. The global `GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION` compartment is also updated (`TF_CONVERSIONMODE_NATIVE` set for Chinese and cleared for English) so the Windows taskbar input indicator follows the same state even when the desktop language bar is hidden. Previous conversion flags are restored on deactivation only if the compartment still matches this service's value. The tooltip retains charset, punctuation, layout, and online/offline/starting details.
- Left click toggles Chinese/English. Right click opens a native context menu with mode, punctuation, charset, backend reconnect, layout, and **Open LLM IME Settings** actions. Native and TSF menus share one item model and the same `OnMenuSelect` handler, so behavior does not diverge. Punctuation/charset changes update local state immediately and POST the authoritative setting on the worker.
- Every DLL process watches the same backend `settings.json` with `ReadDirectoryChangesW`. The existing atomic rename wakes each process to fetch `/api/settings`, synchronizing `pageSize`, `fontSize`, `pageKeys`, `punctStyle`, and `charset` without a server protocol change. Repeated fetch requests coalesce. The camelCase English gate (`camelCaseEnglish`, M33) is read from that same watched `settings.json` file directly by the input state machine (cached by path/mtime/size), so toggling it takes effect on the next keystroke. With `shuangpin` on the backend skips the mixed-input split altogether, and a mixed run containing a non-alphanumeric character leaves the camelCase path, so input falls back to the pure pinyin path (digit keys while composing still commit via CommitRaw).
- On activation the worker first tries the existing pipe session. If unavailable, it reads `runtime/backend-launch.txt` and runs `scripts/start-backend-hidden.vbs` through `wscript.exe //B //Nologo`, then waits for the session with a deadline. Launch attempts are throttled and Stop cancels the wait. Before launching, the worker verifies `runtime/server.json`: a live `llm_ime_backend.exe` that answers `/api/status` with the discovered pid and instanceId is reused, any other live `llm_ime_backend.exe` is terminated first (elevated ones through a UAC `Stop-Process` fallback), a dead pid's discovery file is removed, and the child inherits `LLM_IME_WAIT_PID` so it waits for the old instance to exit before binding. The VBS resolves the current logon session id at launch time, retargets baked per-session paths to it, ensures the data directory exists, and refreshes `runtime/backend-launch.txt` with the values actually used.
- `LLM_IME_BACKEND_SCRIPT` and `LLM_IME_REPO_ROOT` are explicit launch overrides. `LLM_IME_DATA_DIR` follows the backend discovery/data layout. Offline state remains visible in the language bar; raw input and existing reconnect behavior are preserved.

## Install, use, and migrate

Build with `pnpm run ime:build`, then use `apps/ime/scripts/register.ps1 -Execute` only in a test account or VM. Windows does not switch the active/default IME automatically: select LLM IME yourself. Right-click the active LLM IME input-mode item and choose **Open LLM IME Settings** from the menu; this is not the Windows **简体** input indicator. If the desktop language bar is hidden, enable **Settings → Time & language → Typing → Advanced keyboard settings → Use the desktop language bar when it is available** once. Upgrade with `register.ps1 -Execute`, restore the previous version with `rollback.ps1 -Execute`, and remove with `unregister.ps1 -Execute`. See [docs/ime-verification.md](../../docs/ime-verification.md) for the complete real-device checklist.

## Settings and registration

`pageSize`, `fontSize`, `pageKeys`, `punctStyle`, and `charset` come from the existing `/api/settings`; candidate responses can also refresh `punctStyle`. The `camelCaseEnglish` toggle (M33) is read from the `settings.json` file itself — the same file the backend consumes — and gates whether Shift+letter keeps its upper case in the composition; off keeps the previous lowercasing behaviour. Settings are read outside the key thread, candidates can pass queued settings work, and failures leave safe defaults.

Both installation scripts are dry-run by default:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/register.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/unregister.ps1
```

Actual installation is an explicit action in an elevated terminal, preferably in a test account or VM:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/register.ps1 -Execute
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/verify.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File apps/ime/scripts/unregister.ps1 -Execute
```

Registration backs up previous LLM IME DLL/COM state, registers only implemented categories, and enables the current-user zh-CN profile without selecting it. One shared category list drives registration and removal, including immersive/COM-less/secure-mode/input-mode-compartment capabilities and the inline display-attribute property styles; WOW16, audio, and Ink capabilities are not declared. Modern profile registration is supplemented with legacy `AddLanguageProfile` and localized display-name resource metadata for Windows 11 Settings compatibility. Profile icons use zero-based index 0; the obsolete legacy `Register` call is omitted and its stale TIP-root `Enable` value is removed during both registration and cleanup without changing per-user profile enablement. It creates or updates an installer-owned backend launch config but preserves user-owned overrides. Failure rolls back; removal verifies profile/COM cleanup, deletes only installer-owned launch config, and is idempotent. The scripts never edit Preload, register IMM32, stop a process, or touch other input methods.

## Verification still requiring a desktop user

No real installation, visible candidate-window session, live model request, or interactive typing has been performed by automated tests. In a test account/VM, verify live packed candidates, backend stop/restart, rapid typing, partial chains such as `quanjiaobiaodianfuhao`, final user-word learning, all page-key groups and mouse paging, and full/half/auto punctuation including `3.14` and paired quotes.

Also check Notepad, another editor, a browser address bar, Office, and a terminal for focus preservation, inline preedit, continuous composition after partial selection, mouse selection, mixed-DPI monitor moves, caret scrolling, maximized windows, offline recovery, host crashes, and complete uninstall. Real engine user-word learning must be verified against the live backend; the mock verifies wire semantics only.

For M6, explicitly click Windows 11's LLM IME **Options** button, verify the dynamic-port admin opens, verify language-bar left-click mode switching and right-click menu/admin access, stop the backend and use **Start / reconnect backend**, then change page size/font/page keys/punctuation/charset in the admin and confirm all focused applications update. These UI paths were validated through isolated COM, HTTP, file-watch, and command-construction tests only; no browser, backend process, Windows Settings page, or language-bar GUI was opened by automation.
