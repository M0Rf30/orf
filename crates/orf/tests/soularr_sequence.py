# SPDX-FileCopyrightText: 2026 Gianluca Boiano
# SPDX-License-Identifier: GPL-3.0-or-later
"""The calls Soularr makes to slskd, in its order, through slskd-api (pinned 0.2.4).

usage: soularr_sequence.py URL API_KEY QUERY FILENAME

Prints one JSON line on success; any failure raises and exits non-zero.
"""
import json
import sys
import time

import slskd_api

url, api_key, query, filename = sys.argv[1:5]
slskd = slskd_api.SlskdClient(host=url, api_key=api_key)

# The version check: Soularr wants more than 0.22.2.
version = slskd.application.version()
assert isinstance(version, str) and tuple(int(p) for p in version.split(".")[:3]) > (0, 22, 2), version

# Search, poll the state until it is no longer InProgress, read the responses. The peer may
# not have been indexed by the server yet, so a search that finds nothing is repeated.
for attempt in range(5):
    search = slskd.searches.search_text(
        searchText=query,
        searchTimeout=5000,
        filterResponses=True,
        maximumPeerQueueLength=50,
        minimumPeerUploadSpeed=0,
    )
    deadline = time.time() + 60
    while slskd.searches.state(search["id"], False)["state"] == "InProgress":
        assert time.time() < deadline, "the search never finished"
        time.sleep(1)
    state = slskd.searches.state(search["id"], False)
    assert state["state"].startswith("Completed"), state
    responses = slskd.searches.search_responses(search["id"])
    hits = [
        (r["username"], f)
        for r in responses
        for f in r["files"]
        if f["filename"].lower().endswith(filename.lower())
    ]
    if hits:
        break
    slskd.searches.delete(search["id"])
assert hits, f"no response had {filename}: {responses}"
username, hit = hits[0]
folder = hit["filename"].rsplit("\\", 1)[0]

# The folder listing Soularr uses to pick files.
directory = slskd.users.directory(username=username, directory=folder)
listing = directory[0] if isinstance(directory, list) else directory
names = [f["filename"] for f in listing["files"]]
assert filename in names, (names, filename)
size = next(f["size"] for f in listing["files"] if f["filename"] == filename)
assert size == hit["size"]

# Enqueue, then watch the download the way Soularr does.
files = [{"filename": hit["filename"], "size": hit["size"]}]
assert slskd.transfers.enqueue(username=username, files=files)
downloads = slskd.transfers.get_downloads(username=username)
transfer = downloads["directories"][0]["files"][0]
transfer_id = transfer["id"]
deadline = time.time() + 120
while True:
    status = slskd.transfers.get_download(username, transfer_id)
    if status["state"].startswith("Completed"):
        break
    assert time.time() < deadline, f"the download never finished: {status}"
    time.sleep(1)
assert status["state"] == "Completed, Succeeded", status
assert status["bytesTransferred"] == hit["size"], status

# Cleanup, as at the end of a Soularr run.
slskd.transfers.cancel_download(username=username, id=transfer_id)  # a no-op for a finished one
assert slskd.transfers.remove_completed_downloads()
assert slskd.searches.delete(search["id"])

print(json.dumps({"username": username, "filename": hit["filename"], "size": hit["size"]}))
