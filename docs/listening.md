# Listening history, scrobbling and Discord

Local history is always on and needs nothing. Last.fm, ListenBrainz,
str/LISTEN and Discord are independent and off by default.

## Local listening history

Every play and skip is recorded locally. It does not require an account or a
network connection.

| What happened | Recorded as |
| --- | --- |
| the track ended naturally | played |
| half of it, up to four minutes, actually played | played |
| next, previous, stop, or a seek before that point | skipped |
| a crash, decode failure, or quit | interrupted, not skipped |

Paused time does not count.

The history lives in `activity.sqlite`, separate from the rebuildable index,
so a rescan or a replaced remote index cannot erase it. Smart playlists read
it through `playcount`, `skipcount`, `lastplayed` and `never`; see
[Smart playlists](smart-playlists.md).

Only the window that owns playback records a listen. Other windows in the
same session send their transport and setting changes to it, so a listen is
never counted twice.

## Scrobbling

The network providers are independent and off by default.

### Turning a provider on

From the Activity panel:

1. `alt+s` opens the panel.
2. `enter` opens its settings.
3. Choose a provider's authenticate row and paste the credentials it asks
   for. Last.fm asks for its API key and shared secret in turn, then opens
   the browser authorization page. ListenBrainz accepts its single user
   token.

Or from the command line:

```sh
staramp scrobble auth lastfm
staramp scrobble auth listenbrainz
staramp scrobble status
staramp scrobble logout lastfm
```

Last.fm wants an API key and shared secret from your own Last.fm API
application. ListenBrainz wants the user token from your profile.

### str/LISTEN queue

Choose **connect str/LISTEN** in Activity settings or run
`staramp scrobble auth starlisten`. Enter the HTTPS server address without
a path, then paste the device token at the masked prompt. The player checks
write access before saving the server, device identity and token together in
`credentials.toml`. Connecting leaves the enable switch unchanged.

To check the saved connection, choose **test str/LISTEN** in Activity
settings or run `staramp scrobble test starlisten`. This works with submissions
off. It checks write access and confirms that the server still recognizes
the saved account and device. It sends no listens and leaves the saved
credentials, switches and queues unchanged. If the token has expired or
lacks write access, reconnect with a valid write token for that device.

Turn on **str/LISTEN** in Activity settings or set `starlisten = true`
under `[scrobble]`. The default is off. The switch must be on when a tagged
track first qualifies. For a three-minute song, that happens after 90 seconds
of listening. Turning the switch on at 89 seconds includes that play once it
qualifies. Turning it on after 90 seconds leaves that play local, even if
the song is still playing. Earlier listens require a separate history import,
which this build does not provide.

While enabled, star/AMP sends the artist and title to the connected device's
now-playing endpoint when playback starts. This temporary status has a
15-second heartbeat. It clears on pause or stop and expires after 30 seconds
if the connection disappears. It earns no listening credit.

Each new qualifying play gets one event ID that survives restarts. Playing
the song again earns a new ID. The queue keeps the original tags and the
connected server, account and device with each event. Plays queued without
a verified connection stay local and unassigned when you connect later.
When upgrading from a queue-only build, enabled submissions resume for
events that match the connected server, account and device. Disable
`starlisten` before starting the player to keep those events local.

Activity settings show each provider's switch and pending count, including
providers you haven't connected yet. `staramp scrobble status` and
`staramp scrobble snapshot` show these counts, the combined total and the
saved str/LISTEN server. Both commands read local state without contacting
the server. The JSON provider entry includes `server` when a valid HTTPS
address is saved. Use
`staramp scrobble logout starlisten` to clear the credentials and disable
the saved switch. Queued rows stay in the activity database.

### Delivery and retries

Each provider sends independently. The playback owner can keep recording
listens while a provider is offline. Pending submissions and retry deadlines
survive shutdown. str/LISTEN recognizes the original event ID if a reply
was lost after the server saved a listen.

- Temporary failures start a 30-second wait. Each consecutive failure
  doubles it up to one hour. A longer server delay takes precedence.
  **Retry** in Activity settings can shorten the local wait. It always
  respects a server's retry deadline.
- If a provider rejects your credentials, reconnect that provider with
  valid credentials. For str/LISTEN, use the same account and device to
  resume the matching queue.
- A rejected listen stays in local history with an error. Other listens
  can still go through. The pending count includes all unsent records,
  including rejected and unassigned listens. Retry skips those records.

### Mobile delivery

A paired playback device can [send a qualified listen](media-api.md#mobile-listens)
to the private media server. The host saves the play and provider queues in
the same activity database as the desktop. The host worker delivers mobile
listens and the desktop owner delivers desktop listens. Neither replays the
other's queue. The provider switches apply at host acceptance and must also
be on for delivery. Queue status includes both sources.

### What gets submitted

- Eligible listens need real artist and title tags and more than 30 seconds
  of duration. Filenames are never invented as metadata.
- str/LISTEN receives the event and device IDs, original UTC start time,
  artist, title, duration, source and available album and MusicBrainz tags.
  The player withholds listens with recognizable paths, URLs or credential
  patterns in the tags.
- Credentials are stored separately in `credentials.toml` with mode `0600` on
  Unix, never in the ordinary config.

> [!NOTE]
> The `[scrobble]` switches keep working when the Activity panel is hidden.
> `alt+s` changes only whether the panel is drawn.

## Discord Rich Presence

Discord presence is native, local, and opt-in: STAR/AMP talks directly to the
running Discord desktop client's IPC socket. It is not a bot, needs no bot
token, and does not join or read any server.

### Setting it up

1. Create an application named `STAR/AMP` in the
   [Discord Developer Portal](https://discord.com/developers/applications).
2. Copy its Application ID.
3. Set:

```toml
[discord]
enabled = true
client_id = "your-numeric-application-id"
# Optional button on the activity:
lastfm_username = "your-lastfm-name"
```

You can turn an already configured presence on and off from the Activity
panel's settings.

### How it behaves

- It keeps running when the Activity panel is hidden.
- It publishes only from the window that owns playback.
- It shows play/pause and elapsed time, and clears the activity on stop or
  exit.
- The Discord desktop client must be running. Discord's browser and mobile
  clients do not expose the local socket.
- Discord's local RPC presents third-party applications as `Playing`, so the
  visible heading is `Playing STAR/AMP`.

### Album art on the card

Album art is sent as a public HTTPS asset, which is the only image form the
Discord RPC bridge can publish; it cannot read STAR/AMP's local cover files.
STAR/AMP uses a tagged MusicBrainz release ID when one exists, then falls back
to an independent MusicBrainz album lookup.

Discord presence never requires Last.fm configuration or authentication.
