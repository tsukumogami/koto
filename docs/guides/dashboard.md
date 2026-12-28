# Dashboard

`koto dashboard` is a terminal view of your koto sessions. The left
pane lists sessions, ordered so the ones that need you come first. The right
pane shows the focused session in four tabs: Summary, History, Remaining and
Session. It needs a terminal at least 80 columns wide to show both panes.

The dashboard gathers every workspace's sessions on one screen: those of every
workspace on this machine, and under the cloud backend those other machines
pushed to the bucket too, each marked `@<machine>`. Each row shows the
session's intent and current state. A narrow list leaves the State column out,
as it does beside the right pane on a terminal of 80 to 96 columns. A session
without an intent is named after its template and state, so its state can still
show there. An intent is whatever was written about the work. That matters on a
shared screen, a screen share or a recording, where a launch shows all of it at
once. See
[What the dashboard reads](cloud-sync-setup.md#what-the-dashboard-reads) for
the remote rows. When a listing reaches one of the ceilings that section names,
`koto dashboard --once` still exits 0, and only its `listing truncated` notice
on stderr shows that remote rows were left out.

## Keys

| Key | Action |
|-----|--------|
| `j`, Down | Focus the next session. When nothing is focused, at launch or after Esc, focus the highlighted row |
| `k`, Up | Focus the previous session. When nothing is focused, focus the highlighted row |
| Enter | Open the focused (or highlighted) session's detail pane. Its data loads straight away, except on the Session tab (see "How it loads") |
| Esc | Return to the list |
| `l`, Right, `h`, Left | Expand (`l`, Right) or collapse (`h`, Left) the focused session's child sessions. Once a top-level session is open, Enter switches between the two |
| `j`, `k`, Down, Up on the Session tab | Once a session is open, walk its context keys instead of the sessions |
| PageDown, PageUp on the Session tab | Once a session is open, move ten context keys |
| Tab | Switch to the next tab |
| `a` | Show or hide finished and abandoned sessions |
| `r` | Read this machine's sessions again now. Rows from other machines update on their own schedule |
| `q`, Ctrl+C | Quit |

## The Session tab

The Session tab shows what a session holds: its facts and the context keys it
has stored. It reads the local copy of the session. It writes no context and no
events, fetches no key content from remote storage, and touches no migration
marker. On a cloud-backed session it does make two small remote reads: the
migration check, and the remote manifest that tells it which keys exist only in
the cloud (see "How it loads" for what that costs).

koto can save what it learns from the bucket in the session's folder, for later
reads. The migration check saves its answer there, unless
`session.cloud.check_window_secs` is 0 (the default is 5). The preview of a
`remote-only` key can save the remote manifest and a note of its version.

For a session on another machine, the tab shows only the facts the bucket holds
about it, and says that its context keys and history live on that machine. The
rest of this section is about this machine's sessions.

The top block lists the session's state, directive, anchor (the directory it
was created in), execution directory, store origin, intent, template, session
id, creation time and machine. A field the session doesn't record prints its
name followed by a dash, for example `Intent: —`, so a missing value is never a
blank. The machine is the exception: a missing one reads `Machine: unknown`.
The directive is shown behind a gutter, up to four lines. A long value,
such as a store path, wraps onto indented continuation lines instead of being
cut at the pane edge; a value that would take more than six lines ends in
`…[cut]`.

Below the facts is the key table, with one row per context key: its name,
recorded size, writer, and where the content lives. The last column reads
`local`, `local, stale` (the local and remote manifests disagree on the key's
hash), `remote-only` (the content is in the cloud store and not on this
machine) or `invalid-name` (the manifest names a key that fails koto's key
rules, so koto never reads it). Names, writers and every other manifest string
are escaped before they're drawn, so control characters and invisible
formatting characters appear as `\u{XXXX}` text rather than reaching your
terminal.

Under the table, the preview shows the key under the cursor. Every line of
preview content starts with a `│ ` gutter, so a value can't pass for a fact or
a table row. What you see depends on the content:

- Text shows up to the first 4096 bytes. A cut ends with a `…[cut]` marker, and
  so does an excerpt too long for the pane.
- Binary content shows its type, recorded size and recorded hash, never the
  bytes. The hash is never split across lines: if the full 64 characters don't
  fit the pane, it shows the first 16 and last 8 around `…`. `koto dashboard
  <name> --detail` prints the full hash.
- A remote-only key shows that it isn't local, with the recorded size and hash.
  koto doesn't download it.
- A key whose content can't be read shows `unreadable` and the reason. The
  other keys keep rendering.

Open a session with Enter, switch to the Session tab with Tab, then use `j`,
`k`, Down and Up to move the key cursor. PageDown and PageUp move ten keys. On
this tab, once a session is open, those keys walk the context keys instead of
the session list; press Esc to go back to the list and pick another session.
In the list view (before Enter), `j` and `k` still move between sessions and
the tab shows whichever session is focused.

### Migrated sessions

If the session was moved to another workspace, the tab shows the facts it can
still read from the local copy, and a dash for the others. The state and the
directive always show a dash. It also shows a banner:

```
migrated to session "<target>" in workspace "<workspace>"
```

Each quoted value comes from the migration marker, so it's escaped and
shortened: `"` and `\` get a backslash, and a value longer than 128 characters
is cut with `…[cut]`. A migrated session has no key table.

### How it loads

The tab reads in the background, so a slow read never holds up the screen or
your keys. While the tab is showing, it loads the facts and key metadata of the
focused session, and loads them again whenever the session's state file
changes. The preview is a second, bounded read of the focused key, kept until
you move to another key or the state file changes, so a session with thousands
of keys doesn't slow the refresh. The key table builds rows only for the part
on screen.

The tab keeps only the session it loaded last. That one shows at once when you
return to it; any other says `Loading session` until its load is back. Until a
preview is back, its pane says `loading`. When a session you're looking at
changes, the tab keeps showing what it last read until the new load is back,
and doesn't mark it as older. Reads run one at a time, so a slow one also
delays the next session you open. Meanwhile you can move around, switch tabs or
quit.

If the session changes during a load, the tab drops that load's result and loads
again, after any outdated loads still waiting. So with a slow bucket, a session
that keeps changing can leave the tab on its old content, or on
`Loading session`, for longer than one load takes.

For the session the tab holds, the state file is the only trigger. Every koto
command that writes a key also appends to the state file, so the tab normally
keeps up; but a change made to the context store directly, outside koto, doesn't
show until the session's next event.

On a cloud-backed session, a load waits for the two remote reads. An unreachable
bucket delays the tab's content until those requests time out. The tab then
shows the local copy, without saying that `remote-only` keys may be missing.
The migration check runs once per session while the dashboard is open, but a
failed manifest read isn't remembered, so the session's next load waits for it
again. Remembering it for a while is tracked in
[koto#337](https://github.com/tsukumogami/koto/issues/337).

The preview of a `remote-only` key can wait on the bucket too: its size and
hash come from the remote manifest, which koto fetches first if it has no
current copy. Meanwhile its pane says `loading`.

This machine's rows in the session list, and the other tabs' data, aren't read
in the background. The dashboard reads them from local files between two draws
of the screen, so a file system that hangs can still stall all of it.
