# Private media API v1

A paired player talks directly to its star/AMP music host. Browsing, streaming
and control work independently of str/LISTEN. The playback owner alone tracks
listening time. Reading bytes, observing a session or sending a command never
submits a listen.

Hosting is off by default. The HTTPS server implements enrollment, device
discovery, browsing, streaming, independent playback sessions and listen receipts. Each
paired player fetches audio and applies its session's transport and volume
locally. The host runs without an audio device. It uses the host account's
[scrobbling settings and credentials](listening.md#scrobbling) for mobile
listens. Keep those credentials on the host.
The loopback mock uses synthetic data and a fixed clock.

## Manage hosting from the desktop

1. Scan a local library with `staramp scan <music-directory>`. Open **Player → Settings**
   (press comma) or **Playlist → Settings**, then **Media Server**.
2. Select **Hosting**. Wait for **Online** and the HTTPS address. The default
   `127.0.0.1:8765` works on this computer only. If the port is busy, free it
   or change the configured port, then select **Retry hosting**.
3. Set a public device name and choose the [permissions](#wire-rules-and-permissions).
   Each new invitation starts with **Library** alone. Choose **Start pairing**
   and enter both lines as one code on the intended client over verified HTTPS.
   The code works once for five minutes. Only the issuing panel shows it.
   Reopening the panel or using another window lets you cancel and start over.
4. Check the device name, grants and short ID under **Paired devices**.
   **Active in last minute** indicates recent authenticated requests. The host
   keeps one approximate last-use time per device. Select **Revoke access**
   and confirm to remove the grant and timestamp. Subsequent requests fail.
5. Select **Hosting** again to stop the listener and cancel a pending code.
   Local playback continues. Existing grants survive until revoked.

Desktop windows sharing a data directory use one host. The desktop opt-in
survives restarts in the private device registry. Hosting runs while a player
session exists, including a detached graphical session. An existing `staramp serve`
appears as **Online · headless**. Turning it off stops that process too.
Starting `serve` alone leaves the desktop opt-in unchanged.

### TLS and LAN access

For a phone, set the host's specific private IP in `config.toml` before
enabling hosting. Restart hosting after changing these settings. Port zero
selects a free port. Use a fixed port for clients that remember an origin.

```toml
[media_server]
bind = "192.168.1.20:8765"
# Optional matching PEM files for a certificate already trusted by clients
# cert = "/absolute/path/to/chain.pem"
# key = "/absolute/path/to/host.key"
```

With both TLS paths omitted, first use generates a self-signed certificate
for that IP using OpenSSL (included in the Nix package, otherwise install
OpenSSL 3 on PATH). The identity lives under `media-tls-<IP>/` in the star/AMP
data directory. Trust only the public `host.pem` obtained directly from the
owner over a trusted channel. Keep `host.key` private. Replace the pair
before the one-year certificate expires, or configure your own trusted
chain and owner-only key. Keep certificate verification enabled.

To exercise Settings on Linux, build the debug binary and run
`python3 scripts/test-media-settings.py` in the development shell with
OpenSSL 3 on PATH. The check uses isolated graphical sessions, a disposable
library, a loopback TLS client and silent ALSA output.

## Serve a local index

Use the account that ran `staramp scan` and the same configured library
root. Supply a PEM certificate chain trusted by the client and valid for
the address or DNS name it uses. Keep the PEM private key
in an owner-only file outside the music directory.

```sh
staramp serve --cert chain.pem --key host.key
```

`serve` (alias `headless`) listens on `127.0.0.1:8765` by default. For LAN
access add `--bind 192.168.1.20:8765` using the host's own private IP.
Only loopback, RFC 1918 IPv4 and IPv6 unique local addresses are accepted
for both listener and peer. Keep the port on the trusted network. The
server prints its listening address. Port zero chooses a free port.
Stop with Ctrl-C. SSH sessions continue independently.

### Pair and revoke a player

In another terminal on the host, give the client a public label and choose
its grants. Run these commands as the same user with the same data directory.
Use a new file in a private directory outside the library.

```sh
staramp devices pair --name Phone --allow library,playback --code-file phone.invite
```

Transfer the code privately to the intended client and delete the invitation
file. Anyone with the code can redeem the grant once within five minutes.
Starting another invitation replaces the pending one.

- `staramp devices cancel` invalidates the pending code only.
- `staramp devices list` shows paired IDs, names and grants.
- `staramp devices revoke DEVICE_UUID` invalidates access on subsequent
  requests, including retries, without restarting the server. To change
  permissions, revoke and pair again.

The client sends `POST /v1/pair` over verified HTTPS with no query or
Authorization header and an `application/json` body containing only a
`code` string. The server consumes the invitation atomically and returns
`device_id`, `permissions` and a new `credential` once. Invalid, expired,
cancelled and reused codes return 401. A lost response requires revoking
the listed device and starting again. Only digests of the random code and
credential go into the host's private `media-devices.sqlite` registry.
Protect backups of this database. Restoring an old copy can restore grants.

The optional legacy `--token-file` accepts one owner-only file containing
32–128 base64url characters without padding. It allows browsing and access
to a separate temporary queue only. Remove the flag and restart to retire it.
Never give a paired client this token.

### iOS client

Add [MediaPairing](../clients/ios) as a local Swift package dependency.
Use an HTTPS origin with the port and a certificate trusted by iOS. Read
the invitation from private user input and clear it after enrollment.

```swift
import MediaPairing

let host = try MediaHost(origin: origin)
let device = try await host.pair(code: invitation)
let inventory = try await host.devices()
```

The client stores the credential in a non-synchronizing Keychain item
scoped to the HTTPS origin. The item is available after first unlock on
this device for background use. A new client for the same origin can
call `devices()` without pairing again. Redirects are refused. Call
`try await host.forget()` for local sign-out. Revoke on the host to
invalidate access. Pairing again does not revoke the previous grant.

On an Apple Silicon Mac with Xcode, Python 3 and OpenSSL, run the signed
probe in a disposable simulator. Choose an installed device type and runtime.
The probe trusts a disposable loopback certificate inside that simulator
and checks the HTTPS exchange, redirects, Keychain access and removal.

```sh
clients/ios/test-simulator.sh com.apple.CoreSimulator.SimDeviceType.iPhone-17 com.apple.CoreSimulator.SimRuntime.iOS-26-5
```

### Library lifetime

The server opens the permanent SQLite index read-only. Run `staramp scan`
separately to refresh it. While a scan writes batches, clients see the last
completed snapshot. Repeat an interrupted scan before starting the server.
An unchanged rescan keeps resource IDs and invalidates paging cursors.
File identity changes can give a replacement track a new ID. A missing tag
or text matching the scanner's filename fallback gets a neutral label,
even when a real tag happens to match that fallback.

Run the isolated live test with OpenSSL on PATH and the pinned dev shell.
It scans disposable silence and seeded noise, verifies a temporary certificate
and checks the API without a display or audio device. It compares original and
converted bytes, cancels one of two active requests and resumes it while the
other continues. Two players read different PCM streams while a remote
pauses one. The test checks both clocks, races two commands at one revision
and verifies that these operations leave the activity database absent.
It then submits a mobile listen, discards the receipt, retries concurrently
and checks history and provider counts after a restart and a rescan.
The test uses no live provider accounts. Add `--slow-stream`
to keep reading past the 30-second timeout.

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
authenticated request, including range retries. Keep credentials out of URLs
and logs. Only successful enrollment returns a credential. The host
determines caller identity and checks the device grant on every request.
Pairing, revocation and TLS setup belong to the live host.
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
| `playback` | Fetch audio, manage the caller's session and submit its listens | `fixture-player` |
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

The paired caller's `/queue` is a view of its session with the same revision.
Both reads and writes require `playback`. A replacement stops playback,
resets index and position to zero, preserves volume and returns the new
queue with the next revision. An empty array clears it. A stale revision
returns 409 and any unknown track returns 404 without applying a partial
change. A rescan removes missing tracks and increments the revision if
the queue changed. It preserves the selected occurrence and position when
possible. If that track disappears, playback stops at index zero.

### Stream

`GET /streams/t_j8M` returns the whole representation with 200,
`Content-Type`, `Content-Length`, a strong `ETag` and `Accept-Ranges: bytes`.
Use the opaque track ID from the library and a playback grant. Each request
has its own file position. A missing file, symlink or changed indexed size
or modification time returns 404. Rescan changed files and refresh the IDs.

The live host selects a representation using `Accept`. It honors MIME types,
`audio/*`, `*/*` and quality weights. The original wins a tie, including when
the header is absent. For example, a client that supports MP3 and PCM can
send `Accept: audio/mpeg, audio/wav;q=0.8`. It receives the original for MP3
and a PCM WAV for FLAC. Send the same preferences on retries.

| Original file | Content-Type |
| --- | --- |
| MP3 | `audio/mpeg` |
| ADTS AAC | `audio/aac` |
| M4A, M4B, MP4 | `audio/mp4` |
| FLAC | `audio/flac` |
| WAV | `audio/wav` |

Original bytes include embedded tags and artwork. The host streams them in
bounded chunks. For CUE spans, other formats or an accepted WAV fallback,
it decodes just the requested audio into 16-bit PCM at the source rate.
Conversion supports mono and stereo up to 768 kHz and 512 MiB of PCM per
request. It prepares a private temporary file before responding, including
on range retries, to give exact byte lengths and validators. Allow for
conversion time and temporary space. An incompatible request returns
406 `not_acceptable`. Connections time out after 30 seconds without progress,
including the initial wait for response headers.

The mock serves the same three-second mono 8 kHz 8-bit PCM WAV for every
valid track.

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
Use the session ID from `GET /devices`. Each paired device with `playback`
gets one in-memory session. Restarting the server discards queues and issues
fresh session IDs. These paired sessions are separate from desktop playback.

#### Desktop transport

With `remote-control`, the live host also returns an optional top-level
`desktop` object in `GET /devices` when the local desktop playback owner is
available. It has `id` (a UUID for this owner), `name` and `session_id`.
Show the name and paired HTTPS origin before enabling commands. Never
infer the desktop from a paired device name or fall back to another player.

Use `GET /sessions/{session_id}` for this target. Its compact response
contains `id` (the session ID), `device_id` (the desktop UUID), positive
`revision`, `state` (playing, paused or stopped), one-based queue `position`
(zero if empty) and track `count`. The desktop keeps its queue and history.
Only `play`, `pause` and `next` are valid actions for this target. Send the
action and observed revision to `POST /sessions/{session_id}/control`.
The worker applies desktop transport semantics and returns the updated
snapshot. No stream, queue replacement or listen submission is necessary.

On 409, read that same target and show its current state before accepting
another command. Never automatically replay Next. A host or owner restart
invalidates the session. Rediscover the desktop and verify the target again.
Disconnected, remote-library and relayed players are unavailable.

#### Move playback

The live desktop accepts `POST /sessions/{session_id}/handoff` with all
three grants. Send a lowercase UUID in `operation`, the observed desktop
`revision` and an `action` object. Use a new operation per step. Retry an
uncertain step with the identical request. The desktop retains the last
64 acknowledgements in memory for this playback worker, scoped by device.
A different request reusing an operation ID fails with 409. Rediscover
the target after a restart.

- `{"type":"preview"}` reads the displayed queue of up to 256 catalog IDs
  and its zero-based index in `handoff`. Duplicate entries stay in order.
  A pending Play Next override, an unindexed track or a stopped desktop
  prevents this move. The phone prepares the chosen stream silently.
- `{"type":"take"}` acknowledges phone readiness at the same revision.
  The desktop releases playback and returns the final index, position
  in milliseconds (`position_ms`), `playing` flag and `clock`. The phone
  seeks before resuming. If preparation fails the desktop keeps playing.
- `give` moves to a stopped desktop. Pause the phone and include `queue`,
  `index`, `position_ms`, `playing` and `clock` inside the action. The host
  resolves every ID locally, opens the track and checks the seek before
  acknowledging. Retire the phone queue only on success. On an uncertain
  reply keep the phone silent and retry the same operation.

The clock carries `occurrence_id`, Unix seconds in `started_at`,
`listened_ms` and `credited`. A credited attempt keeps its original delivery
owner. Pending mobile receipts stay on the phone. An uncredited attempt
continues from the time heard, independent of its seek position.

#### Paired player transport

Live sessions start stopped at revision 1 with an empty queue, index and
position zero and volume 60. Load a track before playing, pausing or seeking.
The live snapshot includes `now_playing_id`, the opaque ID at `queue[index]`
while playing or paused and null when stopped. This is session state only.
Listening history and expiring provider presence belong to the playback owner.

While playing, the host estimates position using a monotonic clock. Ordinary
ticks keep the revision unchanged. Each known track boundary advances the
revision, moving to the next item or stopping at position zero on the final
item. For unknown durations, the player must signal the end with `stop` or
load the next item. Players poll their own session to apply remote changes.
A pause freezes the playhead. The player pauses its output and can close
its stream independently. The mock holds time fixed between commands.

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

### Mobile listens

On the **live host**, send one `POST /listens` per qualifying occurrence
with the paired player's bearer credential and up to 16 KiB of
`application/json`. A playback grant is required. A remote controller
must leave submission to the player that produced the audio.

Assign a fresh non-nil UUID to each playback attempt, including a repeat
of the same track. Persist the occurrence and its start time on the player.
Use the durable `device_id` from pairing or `GET /devices`. A session ID
changes on restart and cannot identify a listen. Use lowercase hyphenated
UUIDs and UTC Unix seconds for `started_at`.

```json
{"device_id":"cb230cf7-e6dc-4073-85ba-3f71fc99ff00","occurrence_id":"73293c04-d26d-4aec-83b7-f32f413c8576","track_id":"t_example","started_at":1796000000,"listened_ms":90000}
```

Count actual audio heard, excluding pauses and skipped audio. A seek starts
a new attempt. Freeze the request at qualification and keep it until the host
returns a matching receipt, including across offline playback and restarts.
The host trusts the paired player's listening clock and checks the elapsed
time and indexed duration. The track must have artist and title tags, a
known duration over 30 seconds and at least half its duration or four minutes
heard, whichever comes first. Only send the opaque track ID. The host looks
up the original tags and rejects private metadata.

A 200 response acknowledges the local transaction. The host saves the
receipt, one local play and one delivery per provider enabled when the
host first accepts the occurrence. Provider responses arrive independently.

```json
{"device_id":"cb230cf7-e6dc-4073-85ba-3f71fc99ff00","occurrence_id":"73293c04-d26d-4aec-83b7-f32f413c8576","event_id":"03aa888c-f518-4651-9b9a-0432324a7000"}
```

Retry the same body after a lost response or a 503. The same device and
occurrence return the original receipt even after track removal. Changing
the track, start time or listening time returns 409 `occurrence_conflict`.
A different paired identity returns 403 `forbidden` when claiming this device.
A missing track on first submission returns 404 `not_found`. An ineligible
listen returns 422 `ineligible`. These errors do not queue new deliveries.

The host maps each device and occurrence pair to one `event_id`. It uses
that ID for str/LISTEN retries under the verified host token's device ID.
The paired phone's ID stays in the local receipt. Leave `serve` running for
mobile delivery. Restarting it resumes outstanding work. The desktop
playback owner continues to submit desktop plays independently.

### Errors

All API errors use the same JSON envelope with a fixed code. Never echo a
request target, rejected field or host exception. Missing, invalid, duplicate
or revoked credentials return 401 `unauthorized`. Insufficient grants return
403 `forbidden`. Unknown routes and absent resources return 404 `not_found`.
Invalid requests return 400 `bad_request`, `bad_page` or `bad_control`.
Oversize commands return 413 `too_large` and a wrong media type returns
415 `expected_json`.
