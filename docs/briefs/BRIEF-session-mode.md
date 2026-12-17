---
schema: brief/v1
status: Accepted
problem: |
  Whether an agent session counts as interactive is fixed when it's launched
  or kept in one watcher's private record. Nothing can say "the owner is in
  this session now" and have that lapse by itself when the saying stops, so
  a crashed program can leave a session marked interactive forever.
outcome: |
  Any program asks koto whether a session is interactive right now and gets
  yes or no with the reason. Presence reported by a program lapses on its
  own, a mode a person set by hand stays until changed, and a session with
  no recorded mode reads as interactive.
motivating_context: |
  Two drafts proposed a home for a session's mode, tsukumogami/koto#926 and
  tsukumogami/niwa#849, both written for a watcher feature that was later
  dropped. This brief reframes koto#926 around a mode that follows whether
  the owner is present, taking from niwa#849 the field that says whether a
  mode came from the launch or was set by hand.
---

# BRIEF: session-mode

## Status

Accepted

## Problem Statement

One person runs many agent sessions. Some they're working in; most carry on
alone. Tools that act on a session's behalf need to know which is which right
now: a session watcher deciding whether to dismiss a dialog, a removal rule
deciding whether to keep a finished unit, and a check deciding whether a
session that stopped with nothing to wake it should be pushed to carry on. A
wrong "interactive" leaves an unattended session stuck behind a dialog. A
wrong "non-interactive" dismisses a dialog the owner was about to answer.

Today the answer is a value set when a session is launched, kept in the
launcher's own record. It doesn't change as the owner moves between sessions,
and koto, which keeps an anchor for every agent session, records none of it.
A person or skill working inside a koto-driven session has nowhere durable
to say "I'm here" or "carry on alone" that the session's successors and other
tools can read back.

Presence is the hard part. A program acting for the owner, such as a desktop
window that knows which session the owner has open, can report that the owner
is in a session. But a report that stays true until someone retracts it is
only as reliable as the program: if it crashes, the session reads as
interactive forever and nothing gets it moving again.

## User Outcome

Anyone, a watcher included, asks koto whether one session is interactive at
this moment and gets a yes or no with the reason behind it: a program
reported the owner present (and which program), the owner set the mode by
hand, a person was recently active, or there's no record at all. A program's
report holds only while it keeps renewing it, so when the program stops for
any reason, its own death included, the session goes back to non-interactive
with no one running a command. A mode the owner sets by hand stays until the
owner changes it, whatever any program reports. The mode a session was
launched with is kept apart from a hand-set one, so a launch default never
passes for the owner's choice. A session nobody recorded a mode for reads as
interactive, with that reason given, so its dialogs aren't dismissed on a
guess.

koto keeps working the same with no watcher present, and its commands never
name any particular watcher.

## User Journeys

### The owner opens a session in a desktop window

**User:** the owner, through a program acting for them.

**Trigger:** the owner selects an agent session in their window, looks at it
for a while, then closes the window or the program crashes.

**Outcome shape:** while the owner looks, the program renews a short-lived
report and koto reads the session as interactive, naming the program. After
the renewals stop, the session reads as non-interactive once the report's
period runs out, without anyone acting.

### The owner pins a session by hand

**User:** the owner, at a shell or in a turn they typed in the session.

**Trigger:** the owner wants a session left alone, or wants it to carry on
alone, regardless of where they are looking.

**Outcome shape:** the owner sets the mode; koto records it as set by hand,
with who and when, and reads it back that way until it is changed. A program
reporting the owner present or gone doesn't change it.

### The person running a host trusts the watcher with their sessions

**User:** the person who runs a host with dozens of dispatched sessions and
has switched its session watcher on to act while they're away.

**Trigger:** they come back and want to know why the watcher dismissed one
session's dialog and left another's standing, or why a finished unit was
kept.

**Outcome shape:** each decision names the same answer koto gives, with its
reason, read on the watcher's last pass. If koto was uninstalled in the
meantime, the watcher went on with its own record and said so; if koto was
installed but couldn't answer, the session was left alone and the record
says the watcher couldn't tell, naming the session.

### A developer using koto with no watcher

**User:** a developer driving koto workflows in a terminal session they
started themselves, with no watcher installed.

**Trigger:** a skill or script in their session asks koto whether anyone is
there before it decides whether to ask a question or carry on.

**Outcome shape:** with nothing recorded, koto answers interactive with "no
record" as the reason, so the skill doesn't mistake an unrecorded session
for an unattended one; after the developer sets the mode to non-interactive
by hand, the same read answers that, naming the hand-set record.

## Scope Boundary

### In

- koto's record of a session's mode, with who set it, when, and whether it
  came from the launch or was set by hand, following the session across a
  resume or a cleared context.
- A short-lived presence report a program renews, checked for expiry when
  read.
- Recent activity a caller reports, counted for a bounded window.
- One read that answers "interactive now" with its reason, fast enough to ask
  on every pass of a watcher.
- Refusing, inside an agent session, anything that would let an agent pass
  itself off as the owner.
- The shape of the configured command a workspace uses to put koto's answer
  in front of a watcher, and the changes that watcher's side needs, written
  down so the watcher's own work can pick them up.

### Out

- Tying a question dialog to an open question, marking a need as blocking,
  and waking a session when its question is answered. Those belong to the
  design of what a stopped session waits for; this read leaves room for
  that design to answer in the same call.
- Declining permission prompts or pushing a stopped session to carry on.
  Those read this mode but are separate features.
- The desktop window learning when the owner is looking at a session and
  renewing reports. This feature gives it something to renew.
- koto telling a person's typing from a prompt a program delivered. Only the
  program that delivered prompts can tell, so activity is reported to koto
  rather than read by it.
- The watcher's own checks, limits and windows.
