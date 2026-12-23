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
  - a single window per session, and the `slsk://user/path` link handler (same format as Nicotine+); see [links and a single window](#links-and-a-single-window);
  - fluent translations, themes and keyboard shortcuts;
  - Linux: a tray icon (StatusNotifierItem). Its tooltip shows the connection, the transfers and unread private messages; left click shows or hides the window; the menu has Show/Hide, Connect/Disconnect, Hold uploads, Downloads, Private chat, Preferences and Quit. If no tray host is running, the window is never hidden. Preferences, User interface: show the tray icon, close to the tray (the close button hides the window; a second launch or the tray shows it again), start hidden in the tray.
  - Linux: desktop notifications over `org.freedesktop.Notifications`, only while the window is not in front or is hidden in the tray: a file or folder finished downloading, a file finished uploading (off by default), a private message, a mention in a room, a buddy marked to notify coming online, an automation job ending, and the share scan finishing (off by default). Each kind has its own switch under Notifications; clicking one shows the window and opens the chat, room or transfers it is about. These settings are saved in `ui.json`.

### Links and a single window

- The first `orf` desktop launch owns the name `io.github.m0rf30.orf` on the D-Bus session bus and serves `org.freedesktop.Application` there. Starting `orf` again hands over to that window and exits with status 0: the window comes forward (the launcher's `XDG_ACTIVATION_TOKEN`, or `DESKTOP_STARTUP_ID`, goes along so the compositor allows it) and opens the links the new launch was given. This holds with `--remote` too, and `orf` commands such as `orf search` never take part. Without a session bus the window runs on its own, and the log says so.
- `orf slsk://user/Music/Album/track.flac` opens Browse Shares on that user, expands the folders down to the file and selects it. A path that ends in `/` names a folder, and `slsk://user` alone just browses. The link is read as Nicotine+ reads it: percent-decoded (so `%2F` separates parts like `/`), the user ends at the first `/`, and the parts are joined with Soulseek's `\`. *Copy link* in Browse Shares, Downloads and Uploads writes the same format. Several links open several tabs.
- Browsing needs the session: links that arrive before the connection is up wait and open once it is. A link that is not a `slsk://` link, or names no user, shows a notice in the window; one that names a place the user does not share opens their list on its first folder and says so.
- The desktop file claims `x-scheme-handler/slsk`, so browsers and file managers hand `slsk://` links to `orf %U`. If another client keeps the scheme, `xdg-mime default io.github.m0rf30.orf.desktop x-scheme-handler/slsk` takes it over. The Flatpak may own its own name on the bus, so it works there too.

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

By default the app runs the engine in its own process, as Nicotine+ does. To attach to a remote `orfd` instead, start it with `orf --remote https://host:5030 --remote-api-key KEY` (or `ORF_REMOTE` and `ORF_REMOTE_API_KEY`), or fill in the Daemon section of Preferences and restart; the choice is remembered, and Preferences has a way back to the local engine.

### Serving the web UI and API from the desktop

Preferences → Daemon & API has a switch, *Serve the web UI and API from this computer*, with the port (empty is 5030) and the web account (user name, and a password that stays in `orf.toml`). They are the `[daemon.web]` settings `orfd` reads from `orf.toml`; the switch is a preference of the window, in `ui.json`. All of it applies the next time orf starts.

When it is on, orf starts the same daemon as `orfd` inside its own process, on the same `orf.toml` and database, and the window attaches to it over the loopback address with an API key made up for that run, so the engine runs once. The page then shows the addresses to open in a browser (`http://localhost:5030`, and the computer's name when the daemon listens on the network, which `orfd`'s `web.ip_address` decides, all addresses by default) and the web account. With no password set, orf makes one up for each run and shows it there; set one to keep it. The API, the web UI, the relay, webhooks and scripts are the daemon's: [the daemon page](daemon.md) describes them. *Stop serving* on the same page goes back to the window's own engine at the next start.

- Closing the window stops the server and ends the Soulseek session before orf exits; the ports are released.
- A restart the daemon asks for (`PUT /api/v0/application`) restarts it inside the process; the window stays open and reattaches. It keeps the port the process started with, so a changed port applies at the next start of orf.
- If the port is taken, orf says so (in a message and on the Daemon page) and runs with the window's own engine for that run: two engines never share one database.
- A window set to attach to an `orfd` (`--remote`, or *Attach on next start*) wins over serving: that window is only a window, and the page says so.
- Only one orf window runs per session, so a second launch does not start a second server.

## In the browser

The same interface is compiled to WebAssembly with trunk, using the same setup as aulos. In the browser it always talks to an `orfd` daemon over HTTP and WebSocket, through the same `RemoteBackend` the desktop app uses to attach. The Soulseek engine never runs in the browser, because browsers cannot open TCP connections or accept incoming ones from peers.

- `orfd` embeds the bundle (compressed; browsers take brotli over HTTPS and gzip over plain HTTP) and serves it at the root of its URL base, so opening the daemon's address gives you the full client. Browsers get the page without signing in first; the page shows a sign-in form (plain HTML fields, so paste and password managers work), then the app talks to `/api/orf/v1` on the same origin with the session cookie. The sign-out button at the right of the title bar (also under Preferences › Daemon & API) ends the login on the daemon: the token stops working wherever it was copied, the cookies clear and the form comes back. A desktop window attached to an orfd with `--remote` has the same button. Selection, pause and resume, Retry and the Clear buttons work there too: they use the daemon's `/transfers/batch`, `/transfers/{id}/pause`, `/transfers/{id}/resume` and `DELETE /transfers/{direction}/succeeded|failed` endpoints.
- A GitHub Pages build starts with a "connect to your orfd" screen: the daemon's address and an API key, or an account's user name and password. For that, the daemon must allow the Pages origin (CORS) and be reachable over HTTPS, since browsers block an HTTPS page from calling a plain-HTTP address; the screen says so when that is the reason it cannot connect. See [CORS](daemon.md#cors).
- The window follows its width: below 760 px it is a phone layout, with a bottom tab bar (Search, Downloads, Streams, Chat, More), one column, results and transfers as cards, and the search filters in a sheet (the folder/flat switch and the sort order are desktop-width only).
- The WebAssembly bundle is about 14 MB, 5 MB compressed with brotli, which is what `orfd` serves over HTTPS, and 7 MB with gzip, which browsers get over plain HTTP.
- The bundle needs WebGPU or WebGL2. Without either, the page says so instead of staying blank.
- Settings you change in the browser are saved on the daemon and apply at its next start; that includes webhooks and scripts (the desktop's own engine applies them when you press Apply). Importing settings from Nicotine+ or slskd is not available remotely.

To build the bundle yourself: `just web` (needs trunk and the `wasm32-unknown-unknown` target) writes `crates/orf-web/dist`; the next build of `orfd` embeds it. Without it, `orfd` still builds and serves a page that says the UI is missing (`ORF_WEB_DIST` points the build at another directory).

Back to the [documentation index](../README.md).
