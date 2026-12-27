"""Probe helper for scripts/check-claude-code-conventions.sh.

Reads what a Claude Code release ships as bytes and checks the conventions
koto depends on, as listed in
tests/fixtures/native-workflows/claude-code-conventions.json. There are two
sources: the release's executable, and the types published for it in the agent
SDK package (sdk.d.ts). Both are someone else's: this helper never runs,
imports or decodes them. It memory-maps each file read-only and only searches
it, so a hostile file can at worst make a probe pass or fail wrongly.

From 2.1.339 on the executable is compiled ahead of time and holds no
JavaScript source text. Its names are still there, but stored once each, away
from the code that uses them, and one name can be stored as part of a longer
one. So neither what stands near an anchor nor a name found alone says anything.
A convention probed in the executable is then `not checked`, never `ok`, and
fails only when one of the names it lists under `gone` stands nowhere
in the file. That depends on the source text alone: a release that has it and lacks a
name fails.

Run it with `python3 -I`, which keeps the interpreter from importing anything
from the current directory, the script's directory or the user's site-packages.

Subcommands:

  expectations <file> [--alter <slug>]
      Validates the expectations file and prints the package name and the
      tarball member of the executable, then of the types, one per line. With
      --alter, also checks the slug names a convention.
  extract <tarball> <member> <out> <max-bytes>
      Copies the one tarball member named <member> to <out>, refusing a link,
      a duplicate entry, or a member larger than <max-bytes> (counted while
      streaming, so a compressed bomb stops at the cap). Nothing else in the
      tarball is written anywhere.
  integrity <file>
      Prints the file's Subresource Integrity string, `sha512-<base64>`, the
      form npm reports as a release's `dist.integrity`, so the guard can tell
      whether a cached tarball is the one the registry published. The file is
      only read.
  types-version <registry-json> <version>
      Prints the SDK version published for Claude Code <version>, read from
      what `npm view --json <package>@<range> version claudeCodeVersion`
      printed.
  types-release <package.json>
      Prints the Claude Code version the SDK's own package.json names.
  scan <file> executable=<path> [types=<path>] [--alter <slug>]
      Evaluates every probe of every convention against its source and prints
      a FAIL line per failing probe, a NOT CHECKED line per convention that
      could not be looked at, then one result line per convention. With
      --alter, applies that convention's demonstration mutation to a private
      copy-on-write map of its source first; the file itself is never written.
  self-test <file>
      Checks the guard against itself, with no release and no network: builds
      synthetic evidence from the expectations alone (each probe's anchor
      followed by its token), requires every convention to pass on it, then
      applies each convention's demonstration mutation in turn and requires
      that convention to fail. Planted cases follow: every token in an unrelated
      place has to fail its probe, and so does a name without an anchor that
      stands only inside a longer one; an executable without source text has to
      leave its conventions not checked, while each lost name one of them lists
      under `gone`, and a loss in the types, still has to fail. Exits 1 when any
      of those doesn't hold, so a probe or a demonstration that no longer
      catches anything fails here before it can pass a real release silently.

Exit statuses: 0 every convention holds (self-test: the guard caught every
case), 1 a convention failed (self-test: the guard missed one), 2 a package,
the executable or the types could not be read, 3 the expectations file is bad,
4 nothing failed but at least one convention was not checked, 64 usage, 70 an
internal error. A crash must never exit 1, which would read as a
convention failure, so main() maps any unexpected exception to 70.
"""

import base64
import hashlib
import json
import mmap
import os
import re
import sys
import tarfile

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_OBTAIN = 2
EXIT_INPUT = 3
EXIT_NOT_CHECKED = 4
EXIT_USAGE = 64
EXIT_INTERNAL = 70

# A convention's result, as printed.
OK = "ok"
FAILED = "FAIL"
NOT_CHECKED = "not checked"

EXECUTABLE = "executable"
TYPES = "types"
# The two sources a convention can name, in the order they are printed, each
# with the packages it may come from.
SOURCES = {
    EXECUTABLE: re.compile(r"^@anthropic-ai/claude-code-[a-z0-9][a-z0-9-]*$"),
    TYPES: re.compile(r"^@anthropic-ai/claude-agent-sdk$"),
}
VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
MEMBER_RE = re.compile(r"^[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*$")
SLUG_RE = re.compile(r"^[a-z][a-z0-9-]*$")
# A probe with no anchor passes on the token appearing anywhere, so the token
# has to be distinctive on its own (CLAUDE_CODE_SESSION_ID is 22 bytes).
MIN_UNANCHORED_TOKEN = 12
# The widest window a probe may have. It is the widest one in use, so a window
# can't be widened past it without a change here that a reviewer sees.
MAX_WINDOW = 1_000
# The farthest a block's end is looked for. BaseHookInput, the longest one
# probed, is about 2,200 bytes in the 2.1.358 types.
MAX_BLOCK = 100_000
# Whether an executable holds JavaScript source text: minified source is full
# of arrow functions with a body. Measured: 23,557 in 2.1.316 and 28,876 in
# 2.1.337, against 33 to 45 in the releases without source text, 2.1.339,
# 2.1.347 and four platforms of 2.1.358.
SOURCE_MARK = b"=>{"
MIN_SOURCE_MARKS = 1_000
# Bounds the work one probe can cost on a pathological bundle.
MAX_ANCHOR_HITS = 100_000
CHUNK = 1 << 20


class InputError(Exception):
    """A bad expectations file; the message names what is wrong."""


class ObtainError(Exception):
    """The package does not hold a readable executable."""


class UsageError(Exception):
    pass


def _require(cond, msg):
    if not cond:
        raise InputError(msg)


def _nonempty_str(value):
    return isinstance(value, str) and value != ""


def load_expectations(path):
    """Loads and validates the expectations file, raising InputError."""
    try:
        return _load_expectations(path)
    except InputError as e:
        raise InputError("%s: %s" % (path, e))


def _load_expectations(path):
    try:
        with open(path, "rb") as f:
            data = json.loads(f.read().decode("utf-8"))
    except FileNotFoundError:
        raise InputError("file not found")
    except (OSError, UnicodeDecodeError, ValueError) as e:
        raise InputError("not readable JSON: %s" % e)

    _require(isinstance(data, dict), "top level must be an object")
    _require(data.get("schema") == 2, "schema must be 2")
    sources = data.get("sources")
    _require(
        isinstance(sources, dict) and set(sources) == set(SOURCES),
        "sources must be an object with exactly: %s" % ", ".join(SOURCES),
    )
    for kind, package_re in SOURCES.items():
        where = "sources.%s" % kind
        _require(isinstance(sources[kind], dict), where + " must be an object")
        package = sources[kind].get("package")
        _require(
            isinstance(package, str) and package_re.match(package),
            where + ".package must match %s" % package_re.pattern,
        )
        member = sources[kind].get("member")
        _require(
            isinstance(member, str)
            and MEMBER_RE.match(member)
            and ".." not in member.split("/"),
            where + ".member must be a relative path with no '..' component",
        )
    conventions = data.get("conventions")
    _require(
        isinstance(conventions, list) and conventions,
        "conventions must be a non-empty list",
    )
    seen = set()
    for ci, conv in enumerate(conventions):
        where = "conventions[%d]" % ci
        _require(isinstance(conv, dict), where + " must be an object")
        _require(_nonempty_str(conv.get("name")), where + ".name must be a string")
        slug = conv.get("slug")
        _require(
            isinstance(slug, str) and SLUG_RE.match(slug),
            where + ".slug must be lower-case letters, digits and '-'",
        )
        _require(slug not in seen, where + ".slug %r is repeated" % slug)
        seen.add(slug)
        _require(
            isinstance(conv.get("source"), str) and conv["source"] in SOURCES,
            where + ".source must be one of: %s" % ", ".join(SOURCES),
        )
        if "gone" in conv:
            # Names whose absence means something without source text, and why
            # these and no others.
            gone = conv["gone"]
            _require(
                isinstance(gone, dict)
                and isinstance(gone.get("names"), list)
                and gone["names"]
                and all(_nonempty_str(name) for name in gone["names"])
                and _nonempty_str(gone.get("why")),
                where + ".gone must hold a non-empty list of names and why",
            )
        demo = conv.get("demo")
        _require(isinstance(demo, dict), where + ".demo must be an object")
        dfrom, dto = demo.get("from"), demo.get("to")
        # Same length keeps every other offset in the evidence where it was,
        # so a demonstration changes only the item it names.
        _require(
            _nonempty_str(dfrom)
            and _nonempty_str(dto)
            and len(dfrom.encode()) == len(dto.encode())
            and dfrom != dto,
            where + ".demo needs different from/to strings of the same length",
        )
        probes = conv.get("probes")
        _require(
            isinstance(probes, list) and probes,
            where + ".probes must be a non-empty list",
        )
        items = set()
        for pi, probe in enumerate(probes):
            pw = "%s.probes[%d]" % (where, pi)
            _require(isinstance(probe, dict), pw + " must be an object")
            item = probe.get("item")
            _require(_nonempty_str(item), pw + ".item must be a string")
            # One probe per item, so a FAIL line names exactly one probe.
            _require(item not in items, pw + ".item %r is repeated" % item)
            items.add(item)
            token = probe.get("token")
            _require(_nonempty_str(token), pw + ".token must be a string")
            anchor = probe.get("anchor")
            if anchor is None:
                _require(
                    len(token) >= MIN_UNANCHORED_TOKEN,
                    pw + ".token must be at least %d characters without an anchor"
                    % MIN_UNANCHORED_TOKEN,
                )
                _require("window" not in probe, pw + ".window needs an anchor")
                _require("end" not in probe, pw + ".end needs an anchor")
            elif "end" in probe:
                # The token has to stand inside the block the anchor opens.
                _require(_nonempty_str(anchor), pw + ".anchor must be a string or null")
                _require(_nonempty_str(probe["end"]), pw + ".end must be a string")
                _require("window" not in probe, pw + " takes a window or an end, not both")
            else:
                _require(_nonempty_str(anchor), pw + ".anchor must be a string or null")
                window = probe.get("window")
                _require(
                    isinstance(window, int)
                    and not isinstance(window, bool)
                    and 0 < window <= MAX_WINDOW,
                    pw + ".window must be an integer from 1 to %d" % MAX_WINDOW,
                )
        # Fields koto writes that the release doesn't read, each with the
        # reason. The guard itself ignores them; the offline coverage test
        # (tests/native_workflows_conventions.rs) accepts a shape-fixture field
        # that is either a probe's item or listed here, so leaving a field
        # unprobed is a reviewed choice, never an omission.
        unread = conv.get("unread", [])
        _require(isinstance(unread, list), where + ".unread must be a list")
        fields = set()
        for ui, entry in enumerate(unread):
            uw = "%s.unread[%d]" % (where, ui)
            _require(isinstance(entry, dict), uw + " must be an object")
            field = entry.get("field")
            _require(_nonempty_str(field), uw + ".field must be a string")
            _require(_nonempty_str(entry.get("reason")), uw + ".reason must be a string")
            _require(field not in fields, uw + ".field %r is repeated" % field)
            _require(field not in items, uw + ".field %r also has a probe" % field)
            fields.add(field)
    return data


def find_convention(data, slug):
    for conv in data["conventions"]:
        if conv["slug"] == slug:
            return conv
    raise UsageError(
        "unknown convention %r; known: %s"
        % (slug, ", ".join(c["slug"] for c in data["conventions"]))
    )


def extract(tarball, member, out, max_bytes):
    """Copies the single regular-file entry named `member` to `out`."""
    found = False
    try:
        with tarfile.open(tarball, mode="r|gz") as tar:
            for info in tar:
                if info.name != member:
                    continue
                if found:
                    raise ObtainError("the package lists %s more than once" % member)
                if not info.isreg():
                    raise ObtainError("%s in the package is not a regular file" % member)
                if info.size > max_bytes:
                    raise ObtainError(
                        "%s is %d bytes, over the %d-byte cap" % (member, info.size, max_bytes)
                    )
                src = tar.extractfile(info)
                if src is None:
                    raise ObtainError("%s could not be read from the package" % member)
                # 0o600 and O_EXCL: the copy is never executable and never
                # lands on a file someone else put there.
                fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                written = 0
                with os.fdopen(fd, "wb") as dst:
                    while True:
                        chunk = src.read(CHUNK)
                        if not chunk:
                            break
                        written += len(chunk)
                        if written > max_bytes:
                            raise ObtainError("%s grew past the %d-byte cap" % (member, max_bytes))
                        dst.write(chunk)
                found = True
    except (tarfile.TarError, OSError, EOFError) as e:
        raise ObtainError("the package tarball could not be read: %s" % e)
    if not found:
        raise ObtainError("the package has no %s" % member)


def integrity(path):
    """Returns `sha512-<base64>` for the file at `path`, read in chunks."""
    digest = hashlib.sha512()
    try:
        with open(path, "rb") as f:
            while True:
                chunk = f.read(CHUNK)
                if not chunk:
                    break
                digest.update(chunk)
    except OSError as e:
        raise ObtainError("%s could not be read: %s" % (path, e))
    return "sha512-" + base64.b64encode(digest.digest()).decode("ascii")


def _version_key(version):
    return tuple(int(part) for part in version.split("."))


def types_version(path, release):
    """The newest SDK version whose registry record names `release`."""
    try:
        with open(path, "rb") as f:
            records = json.loads(f.read().decode("utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as e:
        raise ObtainError("the registry's answer could not be read: %s" % e)
    # npm prints one object, not a list, when a single version matches.
    if isinstance(records, dict):
        records = [records]
    if not isinstance(records, list):
        raise ObtainError("the registry's answer is not a list of versions")
    versions = [
        r["version"]
        for r in records
        if isinstance(r, dict)
        and r.get("claudeCodeVersion") == release
        and isinstance(r.get("version"), str)
        and VERSION_RE.match(r["version"])
    ]
    if not versions:
        raise ObtainError("no version names Claude Code %s in claudeCodeVersion" % release)
    return max(versions, key=_version_key)


def types_release(path):
    """The Claude Code version an SDK package.json says it belongs to."""
    try:
        with open(path, "rb") as f:
            release = json.loads(f.read().decode("utf-8")).get("claudeCodeVersion")
    except (OSError, UnicodeDecodeError, ValueError, AttributeError) as e:
        raise ObtainError("its package.json could not be read: %s" % e)
    if not (isinstance(release, str) and VERSION_RE.match(release)):
        raise ObtainError("its package.json names no Claude Code version")
    return release


def find_all(m, needle, limit=None):
    hits = []
    i = m.find(needle)
    while i != -1:
        hits.append(i)
        if limit is not None and len(hits) >= limit:
            break
        i = m.find(needle, i + 1)
    return hits


def apply_demo(m, demo):
    """Rewrites every occurrence of demo.from in the private map."""
    dfrom = demo["from"].encode()
    dto = demo["to"].encode()
    count = 0
    i = m.find(dfrom)
    while i != -1:
        m[i : i + len(dfrom)] = dto
        count += 1
        i = m.find(dfrom, i + len(dfrom))
    return count


def evaluate(m, probe, anchor_cache):
    """Returns None when the probe passes, else the reason it failed."""
    token = probe["token"].encode()
    anchor = probe.get("anchor")
    if anchor is None:
        # The name has to stand by itself: CLAUDE_CODE_SESSION_ID is also the
        # beginning of CLAUDE_CODE_SESSION_IDENTITY_TOKEN.
        alone = rb"(?<![A-Za-z0-9_])" + re.escape(token) + rb"(?![A-Za-z0-9_])"
        return None if re.search(alone, m) else "not_found"
    if anchor not in anchor_cache:
        anchor_cache[anchor] = find_all(m, anchor.encode(), MAX_ANCHOR_HITS)
    hits = anchor_cache[anchor]
    if not hits:
        return "anchor_missing"
    alen = len(anchor.encode())
    size = len(m)
    if "end" in probe:
        end = probe["end"].encode()
        for a in hits:
            start = a + alen
            stop = m.find(end, start, min(size, start + MAX_BLOCK))
            if stop != -1 and m.find(token, start, stop) != -1:
                return None
        return "not_inside"
    window = probe["window"]
    for a in hits:
        lo = max(0, a - window)
        hi = min(size, a + alen + window)
        if m.find(token, lo, hi) != -1:
            return None
    return "not_near"


def has_source_text(m):
    """Whether an executable holds JavaScript source text to probe."""
    return len(find_all(m, SOURCE_MARK, MIN_SOURCE_MARKS)) >= MIN_SOURCE_MARKS


def open_evidence(path, what, writable):
    """Maps the file at `path`; a private, writable copy when asked."""
    try:
        with open(path, "rb") as f:
            if os.fstat(f.fileno()).st_size == 0:
                raise ObtainError("the %s file is empty" % what)
            # ACCESS_COPY is a private mapping: a demonstration mutation
            # dirties only the pages it touches, in memory, and never reaches
            # the file. Without --alter nothing is written at all.
            access = mmap.ACCESS_COPY if writable else mmap.ACCESS_READ
            return mmap.mmap(f.fileno(), 0, access=access)
    except OSError as e:
        raise ObtainError("the %s file could not be read: %s" % (what, e))


def scan(data, paths, alter):
    alter_conv = find_convention(data, alter) if alter else None
    if alter_conv and alter_conv["source"] not in paths:
        raise UsageError("--alter %s needs the %s file" % (alter, alter_conv["source"]))
    evidence = {}
    try:
        for kind, path in paths.items():
            altered = alter_conv is not None and alter_conv["source"] == kind
            evidence[kind] = open_evidence(path, kind, altered)
        if alter_conv:
            demo = alter_conv["demo"]
            count = apply_demo(evidence[alter_conv["source"]], demo)
            print(
                "altering %s: %s -> %s (%d occurrences)"
                % (alter_conv["name"], demo["from"], demo["to"], count)
            )
        lines, results = check(data, evidence)
    finally:
        for m in evidence.values():
            m.close()

    for line in lines:
        print(line)
    for name, result in results:
        print("%s: %s" % (name, result))
    outcomes = dict(results)
    if alter_conv and outcomes[alter_conv["name"]] == NOT_CHECKED:
        # Nothing was shown, so this must not read as a demonstration.
        raise UsageError(
            "--alter %s shows nothing here: %s is not checked on this release"
            % (alter, alter_conv["name"])
        )
    if FAILED in outcomes.values():
        return EXIT_FAIL
    return EXIT_NOT_CHECKED if NOT_CHECKED in outcomes.values() else EXIT_OK


def check(data, evidence):
    """Evaluates every probe of every convention against its source.

    `evidence` maps a source's name to a map or a bytes-like object, which is
    only searched. Returns the FAIL and NOT CHECKED lines, and a (convention
    name, result) pair per convention, in file order. Every convention is
    evaluated, so one break never hides another.

    A probe in an executable without source text is not evaluated, whether it
    would pass or not: neither answer would mean anything.
    """
    caches = {kind: {} for kind in evidence}
    source_text = EXECUTABLE in evidence and has_source_text(evidence[EXECUTABLE])
    lines = []
    results = []
    for conv in data["conventions"]:
        kind = conv["source"]
        name = conv["name"]
        if kind not in evidence:
            lines.append("NOT CHECKED %s: no %s file was given" % (name, kind))
            results.append((name, NOT_CHECKED))
            continue
        result = OK
        skipped = False
        reported_anchors = set()
        for probe in conv["probes"]:
            if kind == EXECUTABLE and not source_text:
                skipped = True
                continue
            reason = evaluate(evidence[kind], probe, caches[kind])
            if reason is None:
                continue
            result = FAILED
            if reason == "anchor_missing":
                # One line per missing anchor, not per probe that uses it.
                if probe["anchor"] not in reported_anchors:
                    reported_anchors.add(probe["anchor"])
                    lines.append('FAIL %s: anchor "%s" not found' % (name, probe["anchor"]))
            elif reason == "not_near":
                lines.append(
                    'FAIL %s: %s not found within %d bytes of "%s"'
                    % (name, probe["item"], probe["window"], probe["anchor"])
                )
            elif reason == "not_inside":
                lines.append(
                    'FAIL %s: %s not found inside "%s"' % (name, probe["item"], probe["anchor"])
                )
            else:
                lines.append("FAIL %s: %s not found" % (name, probe["item"]))
        if skipped:
            for lost in conv.get("gone", {"names": []})["names"]:
                if evidence[kind].find(lost.encode(), 0) == -1:
                    result = FAILED
                    lines.append("FAIL %s: %s is gone from the executable" % (name, lost))
            lines.append(
                "NOT CHECKED %s: the executable holds no JavaScript source text to look in" % name
            )
            if result == OK:
                result = NOT_CHECKED
        results.append((name, result))
    return lines, results


def synthetic_evidence(data, source_text=True, unrelated=False):
    """Evidence built from the expectations alone: every probe passes on it.

    Each probe contributes its anchor directly followed by its token (or the
    token alone when it has no anchor) and its end, so a token sits within any
    window of at least its own length. Probes are separated by newlines.

    Without `source_text` the executable lacks the marks of source text and is
    the same otherwise. With `unrelated` each anchored token stands outside its
    window, or behind the end of its block, with nothing else near it.
    """
    parts = {kind: [] for kind in SOURCES}
    if source_text:
        parts[EXECUTABLE].append(SOURCE_MARK * MIN_SOURCE_MARKS)
    gap = b"~" * (MAX_WINDOW + 1) if unrelated else b""
    for conv in data["conventions"]:
        for probe in conv["probes"]:
            token = probe["token"].encode()
            anchor = (probe.get("anchor") or "").encode()
            end = probe.get("end", "").encode()
            if unrelated:
                parts[conv["source"]].append(anchor + end + gap + token + gap)
            else:
                parts[conv["source"]].append(anchor + b"\n" + token + end)
    return {kind: b"\n".join(chunks) + b"\n" for kind, chunks in parts.items()}


def self_test(data):
    """Checks that the probes pass on synthetic evidence, that each
    convention's demonstration mutation makes that convention fail, and the
    planted cases the module docstring lists."""
    caught_all = True

    def expect(holds, label, lines=()):
        nonlocal caught_all
        print("self-test: %s%s" % (label, "" if holds else ": NOT SO"))
        if not holds:
            caught_all = False
            for line in lines:
                print("self-test:   %s" % line)

    base = synthetic_evidence(data)
    lines, results = check(data, base)
    expect(all(r == OK for _, r in results), "unaltered evidence: every convention ok", lines)

    def altered(evidence, conv):
        buf = bytearray(evidence[conv["source"]])
        apply_demo(buf, conv["demo"])
        return check(data, {**evidence, conv["source"]: buf})

    for conv in data["conventions"]:
        lines, results = altered(base, conv)
        expect(
            dict(results)[conv["name"]] == FAILED,
            "--alter %s: %s FAIL, as expected" % (conv["slug"], conv["name"]),
            lines,
        )

    # The right words in an unrelated place: every anchored probe fails, each
    # by itself.
    lines, _ = check(data, synthetic_evidence(data, unrelated=True))
    anchored = [
        "FAIL %s: %s not found" % (conv["name"], probe["item"])
        for conv in data["conventions"]
        for probe in conv["probes"]
        if probe.get("anchor") is not None
    ]
    passed = [want for want in anchored if not any(line.startswith(want) for line in lines)]
    expect(not passed, "every token in an unrelated place: each probe FAIL, as expected", passed)

    # A name without an anchor that stands only inside a longer one.
    for conv in data["conventions"]:
        for probe in conv["probes"]:
            if probe.get("anchor") is None:
                token = probe["token"].encode()
                buf = base[conv["source"]].replace(token, token + b"ENTITY")
                lines, results = check(data, {**base, conv["source"]: buf})
                expect(
                    dict(results)[conv["name"]] == FAILED,
                    "%s only inside a longer name: %s FAIL, as expected"
                    % (probe["item"], conv["name"]),
                    lines,
                )

    # No source text: not checked in the executable, though every anchor and
    # token is there, and unchanged in the types.
    compiled = synthetic_evidence(data, source_text=False)
    lines, results = check(data, compiled)
    needs_text = {
        conv["name"]
        for conv in data["conventions"]
        if conv["source"] == EXECUTABLE
    }
    expect(
        all(r == (NOT_CHECKED if name in needs_text else OK) for name, r in results),
        "no source text: %s not checked, the rest ok" % ", ".join(sorted(needs_text)),
        lines,
    )

    for conv in data["conventions"]:
        for lost in conv.get("gone", {"names": []})["names"]:
            name = lost.encode()
            buf = compiled[conv["source"]].replace(name, b"~" * len(name))
            lines, results = check(data, {**compiled, conv["source"]: buf})
            expect(
                dict(results)[conv["name"]] == FAILED,
                "no source text, %s gone: %s FAIL, as expected" % (lost, conv["name"]),
                lines,
            )

    # A loss in the types still fails there.
    for conv in data["conventions"]:
        if conv["name"] not in needs_text:
            lines, results = altered(compiled, conv)
            expect(
                dict(results)[conv["name"]] == FAILED,
                "no source text, --alter %s: %s FAIL, as expected" % (conv["slug"], conv["name"]),
                lines,
            )
    print("self-test: %s" % ("ok" if caught_all else "FAIL"))
    return EXIT_OK if caught_all else EXIT_FAIL


def _pop_alter(args):
    if "--alter" not in args:
        return args, None
    i = args.index("--alter")
    if i + 1 >= len(args):
        raise UsageError("--alter needs a convention slug")
    return args[:i] + args[i + 2 :], args[i + 1]


def run(argv):
    if not argv:
        raise UsageError(
            "expected a subcommand: expectations, extract, integrity, types-version,"
            " types-release, scan or self-test"
        )
    cmd, args = argv[0], argv[1:]
    if cmd == "expectations":
        args, alter = _pop_alter(args)
        if len(args) != 1:
            raise UsageError("expectations <file> [--alter <slug>]")
        data = load_expectations(args[0])
        if alter is not None:
            find_convention(data, alter)
        for kind in SOURCES:
            print(data["sources"][kind]["package"])
            print(data["sources"][kind]["member"])
        return EXIT_OK
    if cmd == "extract":
        if len(args) != 4 or not args[3].isdigit():
            raise UsageError("extract <tarball> <member> <out> <max-bytes>")
        extract(args[0], args[1], args[2], int(args[3]))
        return EXIT_OK
    if cmd == "integrity":
        if len(args) != 1:
            raise UsageError("integrity <file>")
        print(integrity(args[0]))
        return EXIT_OK
    if cmd == "types-version":
        if len(args) != 2:
            raise UsageError("types-version <registry-json> <version>")
        print(types_version(args[0], args[1]))
        return EXIT_OK
    if cmd == "types-release":
        if len(args) != 1:
            raise UsageError("types-release <package.json>")
        print(types_release(args[0]))
        return EXIT_OK
    if cmd == "scan":
        args, alter = _pop_alter(args)
        paths = {}
        for arg in args[1:]:
            kind, eq, path = arg.partition("=")
            if kind not in SOURCES or not eq or not path or kind in paths:
                raise UsageError("not a source: %r" % arg)
            paths[kind] = path
        if EXECUTABLE not in paths:
            raise UsageError("scan <file> executable=<path> [types=<path>] [--alter <slug>]")
        return scan(load_expectations(args[0]), paths, alter)
    if cmd == "self-test":
        if len(args) != 1:
            raise UsageError("self-test <file>")
        return self_test(load_expectations(args[0]))
    raise UsageError("unknown subcommand %r" % cmd)


def main():
    try:
        return run(sys.argv[1:])
    except InputError as e:
        print("claude_code_conventions: %s" % e, file=sys.stderr)
        return EXIT_INPUT
    except ObtainError as e:
        print(str(e), file=sys.stderr)
        return EXIT_OBTAIN
    except UsageError as e:
        print("claude_code_conventions: %s" % e, file=sys.stderr)
        return EXIT_USAGE
    except Exception as e:  # noqa: BLE001 - see the module docstring
        print("claude_code_conventions: internal error: %r" % (e,), file=sys.stderr)
        return EXIT_INTERNAL


if __name__ == "__main__":
    sys.exit(main())
