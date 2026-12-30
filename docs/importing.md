# Reviewing new music before it joins the library

`staramp import` is a dedicated review mode for music that has not earned a
place in the permanent library yet. You listen to an inbox in the ordinary
player, and import or reject whole albums from there.

## Setting it up

Press **F2** in the native player to launch STAR/FOLD directly, then review
the selection in a separate desktop window. The equivalent command is
`staramp import --native --pick` in builds with native window support.
F2 in a terminal player uses xdg-terminal-exec or Kitty.

The picker uses `~/.local/bin/starfold` if installed, then falls back to
`starfold` on PATH. Navigate into the inbox folder and press **Ctrl+Enter**. Escape cancels. You can also run `staramp import --pick`
or choose **Import albums with STAR/FOLD** from the desktop launcher.

Interactive `staramp import` opens STAR/FOLD unless you configure a staging root.
The picker starts at that root when available and leaves the setting unchanged.
To configure both roots, use

```toml
[imports]
staging_root = "/path/to/music-inbox"
quarantine_root = "/path/to/rejected-music"
```

Or name the inbox on the command line:

```sh
staramp import ~/Downloads/ALBUMS
staramp import ~/Downloads/ALBUMS --quarantine /somewhere/else
```

To review the same inbox in the native Classic graphical rack, run this in
Kitty (or a terminal with the STAR/CORE graphics integration):

```sh
staramp import --graphical ~/Downloads/ALBUMS
```

Ordinary players can stay open and keep playing. The reviewer auditions
tracks independently, leaving the player queue, media keys, history and saved
session alone. Only one reviewer can use `imports.sqlite` at a time.

The graphical reviewer uses a
separate import session and the same staging index, duplicate decisions, and
verified import transactions as the terminal reviewer. Right-click an album
heading or one of its tracks to import or reject the whole album, including
when its heading is folded. The graphical flag currently reviews local staging
directories; it does not start an SSH import session.

When no quarantine is configured, the first form uses the sibling directory
`~/Downloads/ALBUMS-rejected`.

> [!IMPORTANT]
> The staging, library and quarantine directories must be three separate
> places. None may sit inside another.

## Reviewing

The graphical reviewer shows the album and track totals above the inbox.
With multiple albums it starts with one row per album, oldest first. Click an
album to show its tracks. Use the arrow keys to move between albums or tracks.
Choosing the inbox stages music for review. No files move until you confirm.

Click the checkbox to the left of an album or press **Space** on an album or
one of its tracks. The footer shows how many albums are checked. **IMPORT**
and **REJECT** are dimmed and disabled until you check at least one album.
They apply only to checked albums, even if the cursor moves elsewhere.
The confirmation lists the staging folders and starts on **Cancel**. Use
the mouse wheel or Page Up and Page Down to review long lists. Escape keeps
your checks and closes the dialog.

After confirmation, import asks for each artist folder and any duplicate
decisions in inbox order. Reject moves the checked folders to quarantine.
The review stops on failure. Completed moves stay in place. Right-clicking
a heading or track still opens actions for that album alone.

The artist-directory form supports arrow keys, Home/End, Delete/Backspace,
pasting and clicking to place the caret. Its **Use** and **Back** buttons let
you complete the choice with the mouse. Destination and confirmation rows
highlight on hover and support the mouse wheel.

The two decisions are:

| Action | Does |
| --- | --- |
| **import whole album** | files it into the permanent library |
| **reject whole album** | moves it to quarantine |

An import preserves the album folder name and puts it below the album-artist
directory. Existing and similarly spelled artist directories are offered
before a new one is made.

Starting an import immediately shows an activity indicator. The graphical
reviewer keeps a banner above the footer, even when the playlist is hidden or
scrolled away. Copying and checksum verification show byte-based progress;
installation, library indexing and inbox refresh show their current phase with
an animated indicator. The percentage describes copying and verification, not
the entire transaction. Completion or failure remains visible for 15 seconds.
The terminal reviewer shows the same progress in its playlist title and status
line. Playback controls and navigation remain responsive during the operation.

If an apparent copy of the album already exists, STAR/AMP stops and offers to
keep both versions or replace the old one. Replaced albums are quarantined.

## What an import guarantees

Every import is a filesystem transaction:

1. Every file is copied to a hidden temporary directory beside the
   destination.
2. Each copy is verified with BLAKE3.
3. The album is installed at its final path atomically.
4. The permanent index has to find the new album before the staging copy is
   removed.

A failed copy or scan leaves the source intact and nothing half-installed at
the destination. Tags are never changed to obtain a directory layout.

The inbox's own index is `imports.sqlite`, which is rebuildable and never
confused with the permanent one. After an import or rejection, its refresh runs
in the background. The review retains the selected remaining track, viewport,
folded albums and playback position instead of rebuilding the queue from the top.
