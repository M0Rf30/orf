# Scripts

Scripts are [Rhai](https://rhai.rs) plugins. They react to what happens on Soulseek (a private message, a finished download, a search result) and can answer by sending a message, searching or downloading. They replace Nicotine+'s plugin system and are not slskd's [external scripts](daemon.md#events-webhooks-and-scripts), which start a program from outside.

Scripts run in `orfd` and in the desktop app's local engine, in Rhai, a small scripting language embedded in orf. They are sandboxed: no files, network, processes or modules, and every call has a time limit.

## Using a script

1. Put a `.rhai` file in the scripts folder: `scripts` next to `orf.toml`, or `[scripts] dir`.
2. Switch it on. A script that is not on never runs, and nothing is on until you say so.
   - In the app: *Preferences → Scripts*.
   - In the settings: `enabled = ["auto-reply.rhai"]` under [`[scripts]`](../configuration/settings-and-migration.md#scripts).
   - With the API (see below).
3. Switching on or off applies at once and is kept in `orf.toml`. Switching a script on reads its file again, so that is how an edit is picked up; *Reload* (or `POST /api/orf/v1/scripts/reload`) reads the whole folder again and restarts every script that is on.

Only `*.rhai` files directly in the folder count; hidden files and subfolders are ignored, and a file over 1 MiB is refused. The file name identifies the script.

`GET /api/orf/v1/scripts` and the Scripts page show how each script stands: `disabled`, `running`, or `failed` (it did not load: a syntax error, an exception while loading, or it took longer than `timeout_ms`), the events its handlers listen to, how many events it handled and how many handlers threw, the latest error, and its latest log lines.

## A first script

```rust
// auto-reply.rhai: answers "ping" with "pong".
on("private_message", |event| {
    if event["new"] && event.text.trim() == "ping" {
        send_private_message(event.user, "pong");
    }
});

// Tells the log when a download is in.
on("download_finished", |event| {
    log("got " + event.path + " from " + event.user + " as " + event.file);
});
```

Rhai syntax is close to Rust and JavaScript; see the [Rhai book](https://rhai.rs/book/). `new` is reserved in Rhai, so that key is read as `event["new"]`. A handler is a closure given to `on`, and a closure keeps the variables it uses from the top of the script, so a counter declared there lives across events:

```rust
let seen = 0;
on("room_message", |event| {
    seen += 1;
    if seen % 100 == 0 { log(seen.to_string() + " room messages"); }
});
```

## Events

`on(name, handler)` calls `handler(event)` every time `name` happens; `event` is a map with these keys (in camelCase). The names follow Nicotine+'s plugin notifications, in snake_case. An unknown name is an error, so a typo fails the load instead of silently never firing.

| Event | Keys | Nicotine+ |
|---|---|---|
| `connected` | `username` | `server_connect_notification` |
| `disconnected` | `reason` | `server_disconnect_notification` |
| `private_message` | `user`, `text`, `timestamp`, `new` (false for a message that waited for us offline) | `incoming_private_chat_event` |
| `room_message` | `room`, `user`, `text` (our own messages included) | `incoming_public_chat_event` |
| `joined_room` | `room`, `users` | `join_chatroom_notification` |
| `left_room` | `room` | `leave_chatroom_notification` |
| `user_joined_room` | `room`, `user` | `user_join_chatroom_notification` |
| `user_left_room` | `room`, `user` | `user_leave_chatroom_notification` |
| `user_status` | `user`, `status` (`online`, `away`, `offline`), `privileged` | `user_status_notification` |
| `user_stats` | `user`, `averageSpeed`, `files`, `folders` | `user_stats_notification` |
| `search_started` | `id`, `query` | |
| `search_response` | `id`, `user`, `freeSlot`, `uploadSpeed`, `files` (each `path`, `size`, `bitrate`, `duration`, `sampleRate`, `bitDepth`) | |
| `search_finished` | `id`, `responses` | |
| `download_finished` | `id`, `user`, `path`, `file` (where it was saved) | `download_finished_notification` |
| `download_failed` | `id`, `user`, `path`, `reason` | |
| `upload_finished` | `user`, `path`, `size` | `upload_finished_notification` |
| `upload_failed` | `user`, `path`, `size`, `reason` | |
| `automation_job_completed` | `jobId`, `wantId`, `kind`, `title`, `artist`, `date`, `stage`, `candidate`, `error`, `libraryDir` | |
| `automation_job_failed` | the same; `error` says why | |

A handler that throws does not affect the others; the error is kept as the script's latest error and in its log.

Searches (`search_started` and the rest) include the ones scripts start themselves. The Nicotine+ events that need an answer from the plugin (return codes that stop a message, or notifications of other users' search requests) are not available: orf scripts observe and act; they do not veto.

## Actions

| Call | Does |
|---|---|
| `send_private_message(user, text)` | Sends a private message, which is kept in the chat history like one typed in the app. |
| `say_in_room(room, text)` | Says something in a room that is joined. |
| `search(query)` | Starts a global search, as a user would. Its responses arrive as `search_response` events. |
| `download(user, path)`, `download(user, path, size)` | Queues a download (`size` is optional). It lands in the download directory like any other. |
| `username()` | The account that is logged in, or `()` (nothing). |
| `log(value)`, `warn(value)`, `error(value)` | Write to the script's log (the Scripts page, and orf's own log). `print` and `debug` do the same. A script may write 600 lines a minute; the rest are dropped. |
| `set_timeout(ms, \|\| ...)`, `set_interval(ms, \|\| ...)` | Run a closure later (once, or every period, at least 100 ms); they return an id for `clear_timer(id)`. A script has at most 64 timers. |

An action that cannot be done (not connected, not in that room, a blank text) throws an error the script can catch with `try { … } catch (error) { … }`. The work itself goes on in the background, so a failure of the download or the message after that point is in orf's log, not in the script.

## Limits

| Limit | |
|---|---|
| Time | A call of a handler, a timer, or the load of the script may run `timeout_ms` (1 s by default). After that it is stopped, whatever it does, and counted as an error; the script goes on with the next event. A script cannot catch this. |
| Memory | `memory_limit_mb` per script (32) caps the size of each string, array and map (a value, not the script's total memory), and the depth of its calls and expressions. A script that exceeds it fails the call that did. |
| Actions | `actions_per_minute` per script (60). Calls beyond that throw. |
| Text | An action's text is at most 8 KiB. |
| Queue | A script that cannot keep up loses the events that arrive while 256 wait; they are counted as errors. |

Each script runs on its own thread with its own interpreter and shares nothing with the others. There is no `import`, `eval`, file, network or process API.

## API

| Route | |
|---|---|
| `GET /api/orf/v1/scripts` | Every script of the folder and how it stands. |
| `PATCH /api/orf/v1/scripts/{name}` | `{"enabled": true}` switches a script on or off (404 for a file that is not there). |
| `POST /api/orf/v1/scripts/reload` | Reads the folder again. |

Switching and reloading need a login as the administrator, not an API key: scripts act as your Soulseek account, as the settings do.

Back to the [documentation index](../README.md).
