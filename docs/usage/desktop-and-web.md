# Desktop and browser

This page describes the whole client; what is built so far is tracked in the [roadmap](../development/roadmap.md).

## Desktop app

The `orf` binary is a pure gpui (gpui-ce) app. It covers everything Nicotine+ has, with a new interface designed with the open-design skills; see the [design system](../../design/system/orf/DESIGN.md).

| Area | Contents |
|---|---|
| Tabs | Search Files, Downloads, Uploads, Browse Shares, User Info, Private Chat, Chat Rooms, Interests |
| Side pane | Buddies |
| Dialogs | Wishlist, Preferences (every Nicotine+ section), Log pane, Statistics |
| Tabs Nicotine+ lacks | **Automation** (wanted items and pipeline jobs) and **Streams** |

- **Search filters** are the Nicotine+ ones: include and exclude terms, size, bitrate, country, file type and length. Excluded phrases and search history are kept too.
- **Interests** keeps your likes and dislikes on the server account, so they persist across restarts and clients. It lists what the server recommends for you (and what it would not), the most liked items overall, and users with a similar taste. Click a recommended item to see the items related to it and the users who like it; the magnifier searches for it and the heart adds it to your likes. Every user row opens the profile, and has buttons to browse their files or message them. The browser build and `orfd` expose the same through `GET /recommendations` and `GET /recommendations/{item}`.
- **Chat commands** start with `/` and follow the Nicotine+ `core_commands` set (`join`, `leave`, `pm`, `browse`, `whois`, `ban`, `unban`, `ignore`, `unignore`, `buddy`, `unbuddy`). `/now` says the track playing now in the room or private chat it is typed in.
- **Now playing** (*Preferences → Soulseek → Now playing*) sets where `/now` reads the track from: an MPRIS player (empty takes the first one that runs, for example aulos), the latest track of a ListenBrainz, Last.fm (needs an API key) or Libre.fm user, or the first line a shell command prints. The format uses Nicotine+'s placeholders (`$n` artist - title, `$t` title, `$a` artist, `$b` album, `$c` comment, `$k` track number, `$l` length, `$y` year, `$r` bitrate, `$f` file, `$p` player) and has the five Nicotine+ presets as chips. **Test** reads the track with the values in the form, saved or not, and shows what `/now` would say.
- **Built-in helpers** (*Preferences → Interface → Built-in helpers*) replace the useful bundled Nicotine+ plugins, each with its own switch and settings, off by default: anti-shout (a line in capitals is shown like a sentence), spam filter (ASCII art, walls of text and unwanted phrases), multipaste (a message of several lines goes out as one message per line), leech detector (a message for a user who downloads from you but shares too little; each line of the message is sent separately and `%files%` and `%folders%` stand for the minimums), auto-browse (the shares of the listed users are browsed half a minute after they come online, once each time, and their tab opens in Browse Shares without taking you there) and the now-playing sender (each new track is said in the listed rooms, read from the Now playing source).
- **Integrations** (*Preferences → orf → Integrations*) holds slskd's `integration.webhooks` and `integration.scripts`. A webhook has a name, an address, the events it is sent for, headers (their values are hidden once saved), a timeout, a number of attempts and a switch to accept any certificate; the page shows its last call (delivered or failed, the HTTP status or the error, how many attempts) and **Send a test** calls it with the values in the form. A script is a program run with the event as JSON in `SLSKD_SCRIPT_DATA`: a shell command, or a program with its arguments. They are not the Rhai scripts below. MPD, rmpd and OpenSubsonic servers are set on the Automation page, which the Integrations page links to.
- **Scripts** (*Preferences → Scripts*) lists the Rhai scripts of the scripts folder with a switch for each; see [scripts](scripts.md).
- **Play in aulos** and **Add to rmpd** hand a file to the player through the [streaming](streaming.md) gateway.
- **Desktop integration**:
  - a tray icon (`ksni`) and notifications (XDG portal);
  - a single instance with D-Bus activation;
  - the `slsk://user/path` URL handler (same format as Nicotine+; not implemented yet, so the desktop file does not claim the scheme);
  - fluent translations, themes and keyboard shortcuts.

### Scaling

*Preferences → Interface → Scale* sets the size of the whole interface: Follow system, or 75 % to 200 %. `Ctrl` + `=` and `Ctrl` + `-` step through the scales and `Ctrl` + `0` goes back to 100 %. The scale is saved in `orf.toml` (`[ui] scale`) and is the same in the browser; `ORF_UI_SCALE=150` fixes it for one run.

### Downloads and Uploads

- **Select** with a click, `Ctrl` + click (toggle) or `Shift` + click (a range). A click on a folder selects everything in it, including the files folded behind "N more files"; the folder's box shows a dash when only some of them are selected. `Ctrl` + `A` selects every visible row and `Esc` clears the selection. The bar above the list shows "N selected" with the actions that apply: Pause, Resume, Retry, Cancel, Remove and Open folder.
- **Keys**: `↑` `↓` move the cursor (with `Shift`, they extend the selection), `Space` toggles the row, `Enter` opens the file, `Delete` cancels the active transfers and removes the finished and failed ones. Cancelling an active transfer asks first; `Shift` + `Delete` skips the question.
- **Right-click** a row or a folder for the same actions plus Open file, Open folder and Copy link. Open file and Open folder work when the app and the files are on the same machine.
- **Pause and Resume** stop a download and keep what arrived; Resume continues from the partial file. Uploads are held as a queue: *Hold uploads* lets the running ones finish and starts no new ones, until you release it.
- **Retry** starts a failed or cancelled download over (from its partial file, if one is left). *Clear finished* and *Clear failed* empty those rows from the list.
- The chips (All, Active, Queued, Finished, Failed) and the filter box narrow the list; the selection follows what is shown.
- Transfers are kept in the database: after a restart the list is the same, the downloads that were not over start again, and the paused ones stay paused.

### Keyboard shortcuts

`Ctrl` + `/` lists them (the status bar has the same button). The main ones:

| Keys | Action |
|---|---|
| `Ctrl` + `F` | Search |
| `Ctrl` + `,` | Preferences |
| `Ctrl` + `=` / `Ctrl` + `-` / `Ctrl` + `0` | Zoom in / out / reset |
| `Ctrl` + `/` | Shortcuts |
| `Esc` | Close the dialog, or clear the selection |
| `Ctrl` + `A`, `Space`, `Delete`, `Enter`, arrows | Select all, toggle, remove, open, move (Downloads, Uploads, Wishlist) |

By default the app runs the engine in its own process, as Nicotine+ does. To attach to a remote `orfd` instead, start it with `orf --remote https://host:5030 --remote-api-key KEY` (or `ORF_REMOTE` and `ORF_REMOTE_API_KEY`), or fill in the Daemon section of Preferences and restart; the choice is remembered, and Preferences has a way back to the local engine. An in-process engine can serve the API and web UI when that is turned on in settings.

## In the browser

The same interface is compiled to WebAssembly with trunk, using the same setup as aulos. In the browser it always talks to an `orfd` daemon over HTTP and WebSocket, through the same `RemoteBackend` the desktop app uses to attach. The Soulseek engine never runs in the browser, because browsers cannot open TCP connections or accept incoming ones from peers.

- `orfd` embeds the bundle (brotli-compressed, served as `br` to browsers that take it) and serves it at the root of its URL base, so opening the daemon's address gives you the full client. Browsers get the page without signing in first; the app shows a sign-in form, then talks to `/api/orf/v1` on the same origin with the session cookie. Selection, pause and resume, Retry and the Clear buttons work there too: they use the daemon's `/transfers/batch`, `/transfers/{id}/pause`, `/transfers/{id}/resume` and `DELETE /transfers/{direction}/succeeded|failed` endpoints.
- A GitHub Pages build starts with a "connect to your orfd" screen: the daemon's address and an API key, or an account's user name and password. For that, the daemon must allow the Pages origin (CORS) and be reachable over HTTPS, since browsers block an HTTPS page from calling a plain-HTTP address; the screen says so when that is the reason it cannot connect. See [CORS](daemon.md#cors).
- The window follows its width: below 760 px it is a phone layout, with a bottom tab bar (Search, Downloads, Streams, Chat, More), one column, results and transfers as cards, and the search filters in a sheet (the folder/flat switch and the sort order are desktop-width only).
- The WebAssembly bundle is about 14 MB, 5 MB compressed with brotli, which is what `orfd` serves.
- The bundle needs WebGPU or WebGL2. Without either, the page says so instead of staying blank.
- Settings you change in the browser are saved on the daemon and apply at its next start; that includes webhooks and scripts (the desktop's own engine applies them when you press Apply). Importing settings from Nicotine+ or slskd is not available remotely.

To build the bundle yourself: `just web` (needs trunk and the `wasm32-unknown-unknown` target) writes `crates/orf-web/dist`; the next build of `orfd` embeds it. Without it, `orfd` still builds and serves a page that says the UI is missing (`ORF_WEB_DIST` points the build at another directory).

Back to the [documentation index](../README.md).
