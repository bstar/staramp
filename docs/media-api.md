# Private media API v1

A paired player talks directly to its star/AMP music host. Browsing, streaming
and control work independently of star/LISTEN. The playback owner alone tracks
listening time. Reading bytes, observing a session or sending a command never
submits a listen.

Hosting is off by default. The opt-in HTTPS server implements the library
and queue routes below. The loopback mock also demonstrates the planned
device, streaming and player session routes with synthetic data and a fixed
clock. Neither starts a player or opens provider credentials.

## Serve a local index

Use the account that ran `staramp scan` and the same configured library
root. Supply a PEM certificate chain trusted by the client and valid for
the address or DNS name it uses. Keep the PEM private key and a dedicated
random token in owner-only files outside the music directory. The example uses
an existing certificate and a fresh token file in a private directory.

```sh
umask 077
openssl rand -hex 32 > media.token
staramp serve --cert chain.pem --key host.key --token-file media.token
```

`serve` (alias `headless`) listens on `127.0.0.1:8765` by default. For LAN
access add `--bind 192.168.1.20:8765` using the host's own private IP.
Only loopback, RFC 1918 IPv4 and IPv6 unique local addresses are accepted
for both listener and peer. Keep the port on the trusted network. The
server prints its listening address. Port zero chooses a free port.
Stop with Ctrl-C. SSH sessions continue independently.

This initial host accepts one manually provisioned credential for browsing
and editing a temporary queue. Give it to one trusted client through a
secure channel. Use 32–128 base64url characters without padding or a hex
token. Restart with a fresh token to rotate access. Device pairing, separate
grants, audio streams and control of playback sessions are still mock-only.

The server opens the permanent SQLite index read-only. Run `staramp scan`
separately to refresh it. While a scan writes batches, clients see the last
completed snapshot. Repeat an interrupted scan before starting the server.
An unchanged rescan keeps resource IDs and invalidates paging cursors.
File identity changes can give a replacement track a new ID. A missing tag
or text matching the scanner's filename fallback gets a neutral label,
even when a real tag happens to match that fallback.

Run the isolated live test with OpenSSL on PATH and the pinned dev shell.
It scans disposable silent tracks, verifies a temporary certificate and
checks the API without a display or audio device.

```sh
nix develop --offline -c cargo build --locked --offline
nix develop --offline -c python3 scripts/test-headless.py
```

To also run the [SSH PCM client](ssh-audio.md) while serving, add
`--ssh-host HOST --ssh-config FILE` with an SSH connection back to this
machine as the same user. The client and host share temporary files.

## Try the mock

From the repository root on Linux, run the self-contained HTTP client test
or start a fresh mock for an interactive client.

```sh
nix develop --offline -c python3 scripts/test-media-api.py -v
nix develop --offline -c python3 scripts/mock-media-host.py --port 8765
```

The second command prints its base URL and runs until Ctrl-C. Omit the port
to allocate a free one. The mock only binds IPv4 loopback. In another shell,
use the public fixture label to request the first page.

```sh
curl -H 'Authorization: Bearer fixture-phone' 'http://127.0.0.1:8765/v1/albums?limit=1'
```

[Sample requests, responses and stream headers](../testdata/media-v1.json)
follow the [fixture client](../scripts/test-media-api.py) in order. Each test
starts its own [mock](../scripts/mock-media-host.py). Restart to reset state.

## Wire rules and permissions

Use verified HTTPS on the private network. Only this synthetic mock uses HTTP.
Send exactly one `Authorization: Bearer <device credential>` header per
request, including range retries. Never put credentials in URLs, logs or
responses. The host determines caller identity and checks the device grant
on every request. Pairing, revocation and TLS setup belong to the live host.
Never use a real credential with the mock.

Routes below are relative to `/v1`. Breaking changes get a new major path.
Responses use UTF-8 JSON except for media bytes. Ignore new response fields.
Successful JSON requests return 200. Responses use `Cache-Control: private,
no-store`. Clients must keep private data out of shared caches.

Treat IDs and cursors as opaque, case-sensitive, URL-safe strings. Use IDs
only with the issuing host. Keep library IDs stable across unchanged rescans,
never recycle a removed ID for another resource, and distinguish individual
CUE spans. Resolve identifiers through the host's library map. Never encode a
path in an ID or expose a URI, directory, filename fallback, provider secret
or raw database row. Project safe display tags explicitly, including device
names. Use a neutral display label for missing or path-derived text.

| Grant | Allows | Mock caller |
| --- | --- | --- |
| `library` | Browse and resolve metadata | `fixture-reader` |
| `playback` | Fetch audio and observe or control the caller's session | `fixture-player` |
| `remote-control` | Observe or control another named session | `fixture-phone` has all three |

### Devices

`GET /devices` accepts any valid grant. It returns the authenticated
`device_id`, its `permissions` array and `items` with `id`, `name` and
`session_id`. Device IDs are durable UUIDs. The caller sees itself and,
with remote control, other available players. A null session ID means no
target. Select the local device by identity for independent playback.
Show the chosen remote device name before sending a command. A session ID
alone grants no access.

### Library

1. `GET /albums?limit=1` returns the first page shown below. The decimal
   limit defaults to 25 and ranges from 1 through 100. Follow
   `GET /albums?limit=1&cursor=c_Vt4` until `next_cursor` is null. Keep
   snapshot order stable, breaking ties by ID. If a rescan invalidates a
   cursor, return 400 `bad_page` and restart from the first page.
2. `GET /albums/a_X7p` returns the summary from page two plus
   `"track_ids":["t_j8M","t_4Lq"]` in disc, track and CUE order.
   A null `artwork_id` means no cover.
3. `GET /tracks/t_j8M` returns the track shown below. Use the returned
   ID directly to request its stream. Duration and playhead use integer
   milliseconds. An unknown duration is null and disables time seeks.

```json
{"items":[{"id":"a_k2Y","title":"Daylight","artist":"East Pier","artwork_id":null}],"next_cursor":"c_Vt4"}
```

```json
{"id":"t_j8M","title":"First Star","artist":"East Pier","album_id":"a_X7p","duration_ms":3000}
```

The live server adds these routes. Lists use the same paging rules as
albums. Follow cursors on the same route with the same search term.

| Route | Result |
| --- | --- |
| `GET /artists` | Page of artists with `id` and `name` |
| `GET /artists/{id}` | Artist plus `album_ids` |
| `GET /search?q=first+star` | Page of track objects matching a case-insensitive substring of title, album or artist, up to 256 query bytes |
| `GET /artwork/{artwork_id}` | PNG up to 1024 pixels per side from an indexed folder cover or first track's embedded picture. Missing or unreadable art returns 404 |
| `GET /queue` | Initially `{"revision":1,"queue":[]}` |
| `PUT /queue` | Replace the queue with an `application/json` object of the same shape, using the current revision and ordered track IDs. Limit 16 KiB |

Replacing the queue returns its new contents and increments the revision.
An empty array clears it. A stale revision returns 409 and any unknown
track returns 404 without applying a partial change. A rescan removes
missing tracks and increments the revision if the queue changed. This
queue lasts until the host exits. Editing it never starts playback, edits
the desktop or SSH queue, or records a listen.

### Stream

`GET /streams/t_j8M` returns the whole representation with 200,
`Content-Type`, `Content-Length`, a strong `ETag` and `Accept-Ranges: bytes`.
The mock serves the same three-second mono 8 kHz 8-bit PCM WAV for every
valid track. Real format negotiation and transcoding are separate work.

Send one inclusive byte interval, open end (`bytes=10044-`) or suffix
(`bytes=-8`). Clip the end to the last byte. For example, request
`Range: bytes=10044-10059` for 16 bytes at 1,250 ms in this fixture
(44 header bytes plus 8 bytes per millisecond). The response starts with
these headers followed by the binary slice.

```http
HTTP/1.0 206 Partial Content
Content-Type: audio/wav
Content-Length: 16
Content-Range: bytes 10044-10059/24044
Accept-Ranges: bytes
ETag: "fixture-pcm-v1"
```

Cancel by closing the request. To resume, send the next byte offset and
`If-Range` with the previous ETag. A mismatch returns a full 200 response.
Discard the old partial copy. Invalid, multiple or unsatisfiable ranges
return 416 `bad_range` and `Content-Range: bytes */24044` for this fixture.
Stream reads never change a playhead. Use the decoder's time mapping for
compressed media and issue a separate session seek.

### Sessions and control

Poll `GET /sessions/s_A9v` for the latest snapshot. Each player owns its
queue, zero-based index, playhead, state and integer volume percentage.
The current track is `queue[index]`. A session ID lasts for the lifetime
of that player session, independently of a listen or presence ID. A new
session starts at revision 1. Ordinary clock ticks do not increment it.
The mock holds time fixed between commands, even while playing.

```json
{"id":"s_A9v","device_id":"cb230cf7-e6dc-4073-85ba-3f71fc99ff00","revision":1,"state":"paused","queue":["t_j8M","t_4Lq"],"index":0,"position_ms":0,"volume":60}
```

`POST /sessions/s_A9v/control` accepts a single `application/json` object
up to 16 KiB with the observed positive integer `revision`, an `action`
and exactly its listed arguments. The target is always in the route.

| Action | Additional fields | Effect |
| --- | --- | --- |
| `load` | `queue` of known track IDs and valid integer `index` | Replace the queue, select that item and pause at zero |
| `play`, `pause` | None | Set `playing` or `paused` at the current position |
| `stop` | None | Set `stopped` and reset position to zero |
| `seek` | Integer `position_ms` from zero up to but excluding duration | Move the playhead, preserving state |
| `volume` | Integer `volume` from 0 to 100 inclusive | Set only the target's volume |

```json
{"revision":1,"action":"seek","position_ms":1250}
```

Validate, compare revision and apply atomically on the target. Each accepted
command increments its revision once and returns the complete new snapshot.
Here the response and the next GET both show revision 2 and position 1250.
A repeated revision 1 command returns 409
`{"error":{"code":"stale_revision"}}`. Refresh the target and reconcile
intent before retrying. Rejected commands change nothing.

### Errors

All API errors use the same JSON envelope with a fixed code. Never echo a
request target, rejected field or host exception. Missing, invalid, duplicate
or revoked credentials return 401 `unauthorized`. Insufficient grants return
403 `forbidden`. Unknown routes and absent resources return 404 `not_found`.
Invalid requests return 400 `bad_request`, `bad_page` or `bad_control`.
Oversize commands return 413 `too_large` and a wrong media type returns
415 `expected_json`.
