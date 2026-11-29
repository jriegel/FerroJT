"""Draw every JT of a directory in Siemens JT2Go and save the pictures.

The companion of ``tests/ferrojt_picture.py`` for the other side of the
comparison: one ``<stem>_Jt2Go.png`` next to each ``.jt``, taken from the
viewer's own drawing surface (the machinery of ``tests/jt2go_picture.py``).

The run is resumable — an existing picture is skipped, so an interrupted sweep
continues where it stopped — and it is deliberately single process: JT2Go is a
foreground GUI and the script finds its window by class, so two instances would
grab each other's pictures. A file whose viewport stays empty (a hidden layer
filter, no geometry) gets no picture and a BLANK line, like the FerroJT tool;
a file JT2Go refuses to load at all gets a FAIL line and no picture, so a later
run retries it.

Run it::

    .\\.venv\\Scripts\\python.exe tests\\jt2go_batch.py C:\\Data\\CLA_EXPORT_JR
    .\\.venv\\Scripts\\python.exe tests\\jt2go_batch.py C:\\Data\\CLA_EXPORT_JR --limit 25

Exit code: 0 when every rendered file drew its geometry, 1 when one failed.
"""

from __future__ import annotations

import argparse
import sys
import time
from dataclasses import dataclass
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import jt2go_picture as jt2go  # noqa: E402

#: Suffix every picture gets, mirroring ``ferrojt_picture.SUFFIX``.
SUFFIX = "_Jt2Go"

#: How many "never loaded" files in a row mean something is wrong globally.
#: A JT2Go window left open from an earlier session forwards every file to
#: itself, so the whole sweep would report a false "never loaded" for hours.
CONSECUTIVE_REFUSALS = 3


@dataclass
class Totals:
    """What the sweep did, printed at the end."""

    written: int = 0
    skipped: int = 0
    blank: int = 0
    failed: int = 0
    seconds: float = 0.0

    def describe(self) -> str:
        """One summary line."""
        return (
            f"{self.written} written, {self.skipped} already there, "
            f"{self.blank} blank, {self.failed} failed in {self.seconds:.0f} s"
        )


def sweep(
    jobs: "list[tuple[Path, Path]]",
    exe: str,
    totals: Totals,
    *,
    min_ink: int,
    timeout: float,
) -> None:
    """Render every ``(jt, picture)`` pair that is still missing a picture.

    Gives up after :data:`CONSECUTIVE_REFUSALS` files in a row that JT2Go
    "never loaded": that is the signature of a stale JT2Go window from an
    earlier session, which would turn the rest of the sweep into the same
    false negative. Written pictures are kept, so closing it and re-running
    continues where the sweep stopped.
    """
    refused = 0
    for index, (jt, picture) in enumerate(jobs, 1):
        if picture.is_file():
            totals.skipped += 1
            continue
        started = time.time()
        try:
            raw, width, height = jt2go.render(jt, exe, timeout=timeout)
        except jt2go.Jt2GoError as exc:
            totals.failed += 1
            print(
                f"FAIL {jt} ({exc}, {time.time() - started:.1f} s) [{index}/{len(jobs)}]",
                file=sys.stderr,
                flush=True,
            )
            if "never loaded" in str(exc):
                refused += 1
                if refused >= CONSECUTIVE_REFUSALS:
                    print(
                        f"STOP: {refused} files in a row were never loaded. A JT2Go "
                        "window left open from an earlier session makes every load "
                        "fail; close it (or kill VisView_NG) and run again — the "
                        "pictures written so far are kept.",
                        file=sys.stderr,
                        flush=True,
                    )
                    return
            continue
        refused = 0
        ink = int(jt2go.measure(raw, width, height)["ink"])
        took = time.time() - started
        if ink < min_ink:
            # Nothing but the trihedron: JT2Go sees no geometry either. Leave
            # the file without a picture so it stays visibly missing in the page.
            totals.blank += 1
            print(f"BLANK {jt} ({ink} ink px, {took:.1f} s) [{index}/{len(jobs)}]", file=sys.stderr, flush=True)
            continue
        jt2go.save_png(picture, raw, width, height)
        totals.written += 1
        print(
            f"WROTE {picture.name} ({width}x{height}, {ink} ink px, {took:.1f} s) [{index}/{len(jobs)}]",
            file=sys.stderr,
            flush=True,
        )


def main(argv: "list[str] | None" = None) -> int:
    parser = argparse.ArgumentParser(
        description="Picture every JT of a directory with Siemens JT2Go.",
    )
    parser.add_argument("directory", type=Path, help="the folder that holds the .jt files")
    parser.add_argument(
        "--recursive",
        action="store_true",
        help="also walk the subfolders of the directory",
    )
    parser.add_argument("--exe", help="path to VisView_NG.exe (default: discover it)")
    parser.add_argument(
        "--min-ink",
        type=int,
        default=jt2go.DEFAULT_MIN_INK,
        help=f"ink pixels a picture needs to be kept (default {jt2go.DEFAULT_MIN_INK})",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=jt2go.LOAD_TIMEOUT,
        help=f"seconds to wait for JT2Go to load one file (default {jt2go.LOAD_TIMEOUT:.0f})",
    )
    parser.add_argument("--limit", type=int, help="stop after this many files (for a sample run)")
    args = parser.parse_args(argv)

    try:
        exe = jt2go.find_viewer(args.exe)
    except jt2go.Jt2GoError as exc:
        print(f"jt2go: {exc}", file=sys.stderr)
        return 2

    pattern = "**/*.jt" if args.recursive else "*.jt"
    jobs = [(jt, jt.with_name(jt.stem + SUFFIX + ".png")) for jt in sorted(args.directory.glob(pattern))]
    if args.limit:
        jobs = jobs[: args.limit]

    totals = Totals()
    started = time.time()
    sweep(jobs, exe, totals, min_ink=args.min_ink, timeout=args.timeout)
    totals.seconds = time.time() - started
    print(totals.describe(), file=sys.stderr, flush=True)
    return 0 if totals.failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
