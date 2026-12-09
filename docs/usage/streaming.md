# Streaming

The gateway, the cache and the `/rest` facade are built. The aulos source and the rmpd input and source are developed in those projects and described below as they land.

A Soulseek file can play before its download finishes. `orfd` downloads the file into a cache and serves it over HTTP with `Range` support. Players treat it like any other HTTP stream.

```mermaid
sequenceDiagram
  participant P as aulos / rmpd / Subsonic app
  participant D as orfd StreamManager
  participant L as lib fork
  participant U as uploader peer
  P->>D: POST /api/orf/v1/streams {user, file, size}
  D->>L: download to ProgressiveFile sink, offset 0
  L->>U: QueueUpload
  U-->>L: TransferRequest (slot granted)
  L->>U: file connection, offset 0
  U-->>L: bytes
  L-->>D: write_at(offset, bytes)
  P->>D: GET /stream/{id} Range: bytes=0-
  D-->>P: 206, body follows the download frontier
  P->>D: GET Range: bytes=N- (seek)
  alt N inside downloaded ranges
    D-->>P: 206 from cache at once
  else N past the frontier
    D-->>P: 206, waits for the frontier
  end
```

## How a stream behaves

- **Starting**: playback starts once the uploader grants a slot. The UIs rank peers that advertise a free slot first, and show your place in the queue while you wait.
- **Hand-off**: `POST /api/orf/v1/streams` with `{user, path, size, free_slot, next}` returns the stream's id, state, buffered bytes and cached ranges. `GET /streams`, `GET`/`DELETE /streams/{id}` and `POST /streams/{id}/keep` list, read, cancel and keep. `/stream/{id}` needs no credentials: its id is an unguessable capability from the authenticated call. Its answers carry `X-Orf-Progressive: 1` when the file can be read in any order, which is the hint that lets a player skip the end-of-file read.
- **Cache**: streams are written to a sparse cache file, together with a record of which byte ranges have arrived. The cache has a size cap and evicts least recently used files.
- **Keep**: "Keep" moves a finished stream into downloads, and from there into the [automation](automation.md) import. Play now, keep later.
- **Seeking inside downloaded data** is instant.
- **Seeking past the frontier** waits by default. The peer sends the file in order at full speed, and restarting at an offset would give up our upload slot. orf restarts at an offset only when the gap is large and the peer advertised a free slot in its search result.
- **Next track**: while track k of a folder plays, track k+1 is queued with the same peer, which serves its queue on the same slot.
- **Tags at the end of a file**: players that know orf skip the read of the file's last bytes, which they normally do to find tags stored there (aulos fetches the last 256 KiB). That read would otherwise wait for the whole download. Players that don't know orf still ask for it and simply wait.
- **MP4/M4A with the index (`moov`) after the audio data** can't be played partially. orf detects this in the first 64 KiB and starts playback when the download completes.

## Desktop

The Streams screen lists every stream with its buffer string: filled spans are on disk, the bead is the frontier. Play, Play in aulos (MPRIS `OpenUri`), Add to rmpd (MPD `add`, at `MPD_HOST`/`MPD_PORT`), Keep and Discard act on a stream. The app serves streams to players on a loopback port of its own.

## aulos

- Adds a **Soulseek** source with live search and browsing of users' shares. Each folder is shown as an album.
- Playback reuses aulos's existing seekable HTTP stream, plus a flag that skips the end-of-file tag read. No other engine changes.
- The aulos browser build can stream from `orfd` too, if CORS allows it.

## rmpd

- `add slsk://user/path` works from any MPD client, and `urlhandlers` lists `slsk`.
- A **soulseek** music source browses users and searches.
- HTTP streams become seekable for every URL, not only Soulseek ones. Today rmpd's HTTP input cannot seek.

## Subsonic apps

`orfd`'s `/rest` facade presents Soulseek as a Subsonic server, so any Subsonic client can search and stream from it, phones included. aulos and rmpd can also use it through their existing Subsonic support before their native sources exist.

| Subsonic call | Served by |
|---|---|
| `search3` | A Soulseek search with a wait budget of about 4 s, then cached results |
| `getMusicDirectory`, `getAlbum`, `getSong` | Folders on the peer, shown as albums |
| `stream` | The gateway above |
| `download` | The whole file |
| `getCoverArt` | The folder's image, fetched from the peer |
| `ping`, `getLicense`, `getOpenSubsonicExtensions` | Static answers; `apiKey` auth is supported |

IDs are `base64url(user ‖ path ‖ size)`.

Back to the [documentation index](../README.md).
