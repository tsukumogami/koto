# release extension: koto

koto's declarations for shirabe's `/shirabe:release`, read when it cuts a koto
release.

## Before release

Read before tagging. Nothing here stops a release automatically. A failure in the first two items is a reason to stop and look, and the releaser decides. The last item, the session variable, is the exception: when it fails, the release waits.

- Confirm the newest scheduled run of the Claude Code convention guard passed: `gh run list --workflow claude-code-conventions.yml --event schedule --limit 1 --json conclusion,createdAt,url`. A conclusion other than `success`, or a run more than eight days old, means the conventions haven't been checked against the newest Claude Code release; start `gh workflow run claude-code-conventions.yml -f version=latest` and read its result first.
  - Open the run's page too, at the `url` the command prints, and look for the warning `Claude Code conventions not checked`. The command shows `success` with or without it.
  - A green run with that warning says nothing about the `/workflows` entry or the session variable. It carries the warning on every release without source text (2.1.339 on, so far). The smoke script in the next item covers part of that: whether one entry with one status is drawn. The last item looks at the session variable. Nothing automatic checks that variable or the other status words and fields there; the guide `docs/guides/native-workflows-verification.md` says what a check by hand covers.
- Update Claude Code first, so that this item and the next look at the same, newest release. Then, on a machine with a logged-in Claude Code, `tmux` and `python3`, run `scripts/smoke-native-workflows-render.sh` and get a real result: `rendered`, or `not rendered` with a look at why. Put it in the release notes as `Checked against Claude Code <version>: /workflows entry renders`, or with `not rendered` in place of `renders`.
  - On `unavailable`, read the reason line, find out where the check stopped, and run it again if that can be put right: a missing `tmux`, a login, a screen the script doesn't know yet.
  - If it still can't tell, whoever makes the release decides, and the release notes say `Not known whether the /workflows entry renders in Claude Code <version>: <where the check stopped>`. The `/workflows` entry never blocks a koto release for good.
- With the same Claude Code release, start a new session from a plain terminal (not from inside another session, whose variable it could inherit), have it run `echo "$CLAUDE_CODE_SESSION_ID"`, and look at the value the command prints. It has to be inside a session: in a plain shell the variable is always missing. Compare `claude --version` in that terminal with the version the smoke script printed.
  - The value has to be shaped like a session id: 1 to 128 characters, only letters `A-Z` and `a-z`, digits, `_` and `-`. That is the strictest shape koto asks for: with any other value, at least part of koto doesn't recognize the session.
  - If it's empty or has another shape, the release waits until it's clear why and koto works with what Claude Code sends now. Without the variable koto can't find a session's workflows directory by itself.

## After release

Run in order once the release is published. The version check stops the
list before `niwa apply` when the update didn't land the new binary (tsuku
hasn't seen the release yet, say), so a workspace is never re-applied with the
old one.

- `tsuku update koto`: update the installed koto to the newest release. An
  `@v<version>` install would pin the recipe source's ref, leaving a second or
  pinned install that later updates skip.
- `test "$(koto version | cut -d ' ' -f 1,2)" = "koto $RELEASE_VERSION"`: fail
  unless the binary on PATH reports the released version. `koto version`
  prints `koto X.Y.Z (<commit> <build date>)`, and koto has no `--version`
  flag, so the check compares the first two fields.
- `cd "${RELEASE_WORKSPACE_ROOT:?not in a niwa workspace}" && niwa apply`:
  re-apply every instance of the workspace this repository is in, so its
  instances pick up the new koto.
