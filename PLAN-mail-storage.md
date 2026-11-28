# Mail: what is taking up space, and what can go

## Goal

Help someone with a big mailbox (here: 6.9 GB, ~64k messages, 638 folders)
see where the space goes, slice that several ways, and clear out what is no
longer needed in bulk, safely and recoverably.

## Decisions

- **A Storage view** (`:storage`), not only search syntax. It is an overview
  with breakdowns; any row drills into a normal message list.
- **No state outside the Maildir.** The only thing kept is the existing
  headers index, which is a rebuildable cache. Nothing is journalled.
- **Recoverable = Trash.** Bulk cleanup moves messages to the Trash folder
  (any mail client can restore from there) and is one undo step in rical
  (`u`). The view never expunges; emptying Trash stays the explicit,
  existing "delete from Trash" action.
- **Safe by default.** A cleanup skips flagged and unread messages unless
  the dialog says otherwise, always shows the count and size first, and
  never touches Drafts, Outbox or the Trash itself.
- Whole messages only for now. No stripping attachments out of messages.

## Slices (ways to cut the same messages)

Folder (tree, rolled up), sender, sender domain, age (year / band), size
band, has attachments, state (unread / flagged / answered), duplicates (the
same Message-ID in more than one place). Later: mailing list (List-Id),
per-attachment size and type. Every slice shows messages, bytes and share of
the whole; filters from any slice combine (a chip row you can remove).

## Milestones

1. **Data layer** (`rical-maildir::storage`): scan every folder into the
   index in the background (with progress), then answer breakdowns, filtered
   message lists and duplicates by SQL over the index. Tests, and a timing
   check at real scale.
2. **Storage view**: the window's view with slice tabs, bar rows, totals,
   filter chips, drill-in, all as `:commands` with keys.
3. **Bulk action**: "review these N messages" opens the filtered set as a
   list; `:cleanup` with the safety dialog, move to Trash, one undo step.
   Duplicates keep one copy per account (All Mail when there is one).
4. **More insight**: List-Id and unsubscribe (newsletters never answered),
   attachment sizes and types (index version bump), "probably not needed"
   suggestions that only ever preselect a filter.

Docs (`docs/mail.md`, keys) and a screenshot per milestone that touches the
GUI.

## Findings at real scale (M1)

On a copy of the real index (49k messages, 5.5 GB, 38 of 638 folders
scanned so far) every breakdown takes under 80 ms, duplicates 150 ms, and
the 200 biggest messages 20 ms. So the view can recompute on every click.

- Only folders the index has listed are counted. The view must say "38 of
  638 folders scanned" and offer a background scan (`storage::scan`).
- **Duplicates need the account.** 35k messages (4.3 GB) share a Message-ID
  with another copy, almost all of it Gmail's `[Gmail]/All Mail` mirrored by
  its label folders (Archive, Sent). Deleting from All Mail trashes the real
  message everywhere; deleting a label copy only drops the label. So
  duplicates match within one account (the first folder under the mail
  root), the keeper is the All Mail copy when there is one, and the view
  says why. Never offer to remove the keeper.

## Status

- M1 data layer: done (`rical-maildir::storage`).
- M2 Storage view: done (`gS`).
- M3 bulk action: done. `r` review (a `Place::Found` list, since the
  built-in search re-runs its text as a query), `D` duplicates, `d` cleanup
  with the safety dialog, one undo step (`Undo::Batch`).
  - **Gmail-style accounts** (a folder named All Mail): an extra copy is
    *removed*, not trashed, because moving a label copy to Gmail's Trash
    trashes the message itself, keeper included. The keeper is checked still
    there, same size, before each removal; `u` copies it back (`Undo::Removed`).
  - On the real index: 23,491 extra copies, 3.2 GB, found in 0.65 s (mostly
    Archive, [Gmail]/Important and the Sent folders).
  - Emptying the Trash is not part of this (irreversible); the summary does
    not yet show what is in Trash waiting to be emptied.
- M4: done. The index (version 5) also keeps each message's List-Id and whether it
  was sent in bulk, and a `parts` table of attachments (kind, name, bytes) for
  messages over 256 KB, filled by `storage::analyse` after the folder scan: those
  1,789 messages are 3.9 GB of a 6 GB mailbox, looked inside in ~10 s release.
  New slices Lists, Files (attachment kinds) and Ideas (six presets, each with its
  total); new filters list, bulk, kind. Mailing lists turn out to be small by
  bytes (the big mail is personal attachments), so Ideas and Files lead.
  Side fixes: number keys 1-9/0 now select a slice (they were rejected as
  arguments), `za` (`:fold`) parses, and a test now parses every bound line with
  its arguments.
