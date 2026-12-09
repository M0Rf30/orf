# SPDX-FileCopyrightText: 2026 Gianluca Boiano
# SPDX-License-Identifier: GPL-3.0-or-later

"""Nicotine+ without a GUI, driven by JSON lines on stdin, for the interoperability tests.

Usage: python nicotine_driver.py --config FILE --user-data DIR

Runs pynicotine's own core (the code `nicotine --headless` runs), so what orf talks to is the
real Nicotine+ network stack. Each line of stdin is a JSON command; everything that happens is
printed as a line starting with `@@` followed by a JSON object with an `event` field.

Commands (`cmd`):
  search     term, user          search `user`'s shares (a direct search, so the answer is certain)
  browse     user                request the user's share list
  pm         user, text          send a private message
  join       room                join a chat room
  say        room, text          say something in a joined room
  buddy      user                add a buddy
  download   user, path, size, folder
  quit

Events: ready, search_response, browse, message, room_joined, room_message, buddy_added,
transfer (kind download|upload, user, path, status, bytes, size) on every status change.
"""

import argparse
import json
import queue
import sys
import threading
import time


def emit(**event):
    print("@@" + json.dumps(event), flush=True)


def files_of(entries):
    # (code, virtual path, size, extension, attributes)
    return [{"path": entry[1], "size": entry[2]} for entry in entries or []]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--config", required=True)
    parser.add_argument("--user-data", required=True)
    args = parser.parse_args()

    from pynicotine.config import config
    from pynicotine.core import core
    from pynicotine.events import events

    config.set_config_file(args.config)
    config.set_data_folder(args.user_data)
    core.init_components(enabled_components={
        "error_handler", "network_thread", "shares", "users", "notifications", "network_filter",
        "statistics", "search", "downloads", "uploads", "interests", "userbrowse", "userinfo",
        "buddies", "chatrooms", "privatechat", "pluginhandler",
    })

    def on_login(msg):
        if msg.success:
            emit(event="ready")
        else:
            emit(event="login_failed", reason=str(getattr(msg, "reason", "")))

    def on_search_response(msg):
        if msg.token is None or msg.list is None:
            return
        emit(event="search_response", token=msg.token, user=msg.username,
             files=files_of(msg.list), locked=files_of(msg.privatelist))

    def on_message(msg, **_unused):
        if msg.message_id is None:
            return  # our own
        emit(event="message", user=msg.user, text=msg.message)

    def on_join_room(msg):
        emit(event="room_joined", room=msg.room)

    def on_room_message(msg):
        emit(event="room_message", room=msg.room, user=msg.user, text=msg.message)

    def on_browse(msg):
        emit(event="browse", user=msg.username, files=[
            {"path": folder + "\\" + entry[1], "size": entry[2]}
            for folder, entries in msg.list or [] for entry in entries
        ], locked=[
            {"path": folder + "\\" + entry[1], "size": entry[2]}
            for folder, entries in msg.privatelist or [] for entry in entries
        ])

    for name, callback in (
        ("server-login", on_login),
        ("file-search-response", on_search_response),
        ("message-user", on_message),
        ("join-room", on_join_room),
        ("say-chat-room", on_room_message),
        ("shared-file-list-response", on_browse),
    ):
        events.connect(name, callback)

    commands = queue.Queue()

    def read_commands():
        for line in sys.stdin:
            line = line.strip()
            if line:
                commands.put(json.loads(line))
        commands.put({"cmd": "quit"})

    threading.Thread(target=read_commands, daemon=True).start()

    def run(command):
        kind = command["cmd"]
        if kind == "search":
            core.search.do_search(command["term"], "user", users=[command["user"]],
                                  switch_page=False)
            emit(event="search_started", token=core.search.token)
        elif kind == "browse":
            core.userbrowse.browse_user(command["user"], new_request=True, switch_page=False)
        elif kind == "pm":
            core.privatechat.send_message(command["user"], command["text"])
        elif kind == "join":
            core.chatrooms.show_room(command["room"], switch_page=False)
        elif kind == "say":
            core.chatrooms.send_message(command["room"], command["text"])
        elif kind == "buddy":
            core.buddies.add_buddy(command["user"])
            emit(event="buddy_added", user=command["user"])
        elif kind == "download":
            core.downloads.enqueue_download(
                command["user"], command["path"], folder_path=command["folder"],
                size=command.get("size", 0))
        elif kind == "quit":
            core.quit()

    core.start()
    core.connect()

    seen = {}

    def report_transfers():
        for kind, transfers in (("download", core.downloads), ("upload", core.uploads)):
            for key, transfer in list(transfers.transfers.items()):
                state = (transfer.status, transfer.current_byte_offset)
                if seen.get((kind, key)) != state:
                    seen[(kind, key)] = state
                    emit(event="transfer", kind=kind, user=transfer.username,
                         path=transfer.virtual_path, status=transfer.status,
                         bytes=transfer.current_byte_offset or 0, size=transfer.size)

    while events.process_thread_events():
        while True:
            try:
                command = commands.get_nowait()
            except queue.Empty:
                break
            try:
                run(command)
            except Exception as error:  # a bad command must not end the peer
                emit(event="error", cmd=command.get("cmd"), error=repr(error))
        report_transfers()
        time.sleep(0.1)

    from pynicotine.config import config as final_config
    final_config.write_configuration()


if __name__ == "__main__":
    main()
