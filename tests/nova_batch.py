"""Draw every JT of a directory with the JT Snapshot Engine and save the pictures.

The third column of the comparison: one ``<stem>_Nova.png`` next to each ``.jt``,
alongside the ``_FerroJT.png`` of ``tests/ferrojt_picture.py`` and the
``_Jt2Go.png`` of ``tests/jt2go_batch.py``, this time from the Uber engine of an
installed ``C:\\Tools\\JTSnapshotEngine`` (the machinery of
``tests/nova_snapshot.py``).

Unlike the JT2Go sweep this one talks HTTP to the engine's **server** runner, and
it recycles that server after every file: a warm session only ever renders the
**first** file of its life correctly, and the frames it hands out afterwards are
either the previous scene or a half-loaded one, silently (measured over ten corpus
files: nine later renders all wrong). Recycling costs about 4.5 s per file instead
of about 1 s, which ``--workers N`` buys back by running N engines on N ports —
``--workers 4`` clears a file roughly every 1.4 s. ``--restart-every N`` relaxes
the rule for someone who wants the speed and accepts the risk; ``0`` keeps one
session for the whole run.

The run is resumable, so an interrupted sweep continues where it stopped: an
existing picture is skipped and a file that failed gets no picture and is retried
by the next run. A file whose picture stays empty (a hidden layer filter, no
geometry) gets a BLANK line and no picture. If the engine wedges on one file or
dies, the sweep restarts it and carries on.

The engine also never clears its scene and never checks whether opening the file
worked, so a file it cannot read comes back as the picture of the file before it,
byte for byte. The sweep notices that (identical pixels from different bytes) and
renders the file again on a fresh engine, where such a file can only come back
blank — see ``nova_snapshot.draw``.

Run it::

    .\\.venv\\Scripts\\python.exe tests\\nova_batch.py C:\\Data\\CLA_EXPORT_JR
    .\\.venv\\Scripts\\python.exe tests\\nova_batch.py C:\\Data\\CLA_EXPORT_JR --workers 4
    .\\.venv\\Scripts\\python.exe tests\\nova_batch.py C:\\Data\\CLA_EXPORT_JR --limit 25
    .\\.venv\\Scripts\\python.exe tests\\nova_batch.py C:\\Data\\CLA_EXPORT_JR --server http://127.0.0.1:8787

Exit code: 0 when every rendered file drew its geometry, 1 when one failed.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import nova_snapshot as nova  # noqa: E402

#: Suffix every picture gets, mirroring ``ferrojt_picture.SUFFIX`` and
#: ``jt2go_batch.SUFFIX``.
SUFFIX = "_Nova"

#: How many unusable files in a row mean something is wrong globally rather than
#: with those files: a wedged engine or an engine that cannot read this corpus
#: would otherwise report the same failure for the rest of the sweep.
CONSECUTIVE_REFUSALS = 3


@dataclass
class Totals:
    """What the sweep did, printed at the end."""

    written: int = 0
    skipped: int = 0
    blank: int = 0
    failed: int = 0
    restarted: int = 0
    seconds: float = 0.0

    def describe(self) -> str:
        """One summary line."""
        extra = f", {self.restarted} engine restart(s)" if self.restarted else ""
        return (
            f"{self.written} written, {self.skipped} already there, "
            f"{self.blank} blank, {self.failed} failed in {self.seconds:.0f} s{extra}"
        )


def sweep(
    jobs: "list[tuple[Path, Path]]",
    server: "nova.Engine | nova.RemoteServer",
    totals: Totals,
    *,
    camera: str,
    resolution: str,
    min_ink: int,
    timeout: float,
) -> None:
    """Render every ``(jt, picture)`` pair that is still missing a picture.

    Gives up after :data:`CONSECUTIVE_REFUSALS` unusable files in a row, which is
    the signature of an engine that stopped working as a whole. Pictures written
    so far are kept, so starting the sweep again continues where it stopped.
    """

    refused = 0
    previous: "tuple[str, str] | None" = None
    for index, (jt, picture) in enumerate(jobs, 1):
        if picture.is_file():
            totals.skipped += 1
            continue
        started = time.time()
        try:
            stats, previous = nova.draw_guarded(
                server,
                jt,
                picture,
                camera=camera,
                resolution=resolution,
                timeout=timeout,
                min_ink=min_ink,
                previous=previous,
            )
        except nova.NovaError as exc:
            took = time.time() - started
            message = str(exc)
            # A JSON ``error`` answer is the engine refusing this one file; a
            # hang, a lost connection or a dead server (EngineUnreachable) is
            # the engine itself, and it gets replaced before the next file.
            suspect = isinstance(exc, nova.EngineUnreachable)
            totals.failed += 1
            print(f"FAIL {jt} ({message}, {took:.1f} s) [{index}/{len(jobs)}]", file=sys.stderr, flush=True)
            if suspect:
                totals.restarted += 1
                try:
                    server.restart()
                    print(f"restarted the engine after {jt}", file=sys.stderr, flush=True)
                except nova.NovaError as again:
                    print(
                        f"STOP: the engine will not come back up ({again}). The pictures "
                        "written so far are kept; run the sweep again to continue.",
                        file=sys.stderr,
                        flush=True,
                    )
                    return
            refused += 1
            if refused >= CONSECUTIVE_REFUSALS:
                print(
                    f"STOP: {refused} files in a row could not be rendered. That is the "
                    "engine failing as a whole, not the files; fix it and run again — "
                    "the pictures written so far are kept.",
                    file=sys.stderr,
                    flush=True,
                )
                return
            continue
        refused = 0
        ink = int(stats["ink"])
        took = time.time() - started
        note = ""
        if stats.get("redrawn"):
            totals.restarted += 1
            note = " [redrawn on a fresh engine]"
        if stats["stale"]:
            # Only reachable with ``--server``: not ours to restart, so the frame
            # cannot be trusted and is thrown away rather than kept as a lie.
            totals.failed += 1
            picture.unlink(missing_ok=True)
            print(
                f"STALE {jt} (the picture is identical to the previous file's, so the "
                f"engine may not have opened it; restart the engine and run again, "
                f"{took:.1f} s) [{index}/{len(jobs)}]",
                file=sys.stderr,
                flush=True,
            )
            continue
        if ink < min_ink:
            # Nothing but the background: the engine sees no geometry either.
            # No picture is kept, so the file stays visibly missing in the page.
            totals.blank += 1
            print(f"BLANK {jt} ({ink} ink px, {took:.1f} s){note} [{index}/{len(jobs)}]", file=sys.stderr, flush=True)
            continue
        totals.written += 1
        print(
            f"WROTE {picture.name} ({stats['width']}x{stats['height']}, {ink} ink px, {took:.1f} s){note} [{index}/{len(jobs)}]",
            file=sys.stderr,
            flush=True,
        )



def build_parser() -> argparse.ArgumentParser:
    """The whole command line, shared by the sweep and its workers."""

    parser = argparse.ArgumentParser(
        description="Picture every JT of a directory with the JT Snapshot Engine.",
    )
    parser.add_argument("directory", type=Path, help="the folder that holds the .jt files")
    parser.add_argument(
        "--recursive",
        action="store_true",
        help="also walk the subfolders of the directory",
    )
    parser.add_argument(
        "--out",
        type=Path,
        help="write the pictures here instead of next to the .jt files",
    )
    parser.add_argument("--engine", help="engine directory (default: C:\\Tools\\JTSnapshotEngine)")
    parser.add_argument(
        "--server",
        help="base URL of an engine server already running (it is left running)",
    )
    parser.add_argument("--host", default=nova.DEFAULT_HOST, help="host to bind the started server to")
    parser.add_argument("--port", type=int, default=nova.DEFAULT_PORT, help="port to bind it to")
    parser.add_argument("--log", type=Path, help="keep the engine log here")
    parser.add_argument("--camera", default=nova.DEFAULT_CAMERA, help="engine camera preset")
    parser.add_argument(
        "--resolution",
        default=nova.DEFAULT_RESOLUTION,
        help=f"WIDTHxHEIGHT of the pictures (default {nova.DEFAULT_RESOLUTION})",
    )
    parser.add_argument(
        "--min-ink",
        type=int,
        default=nova.DEFAULT_MIN_INK,
        help=f"ink pixels a picture needs to be kept (default {nova.DEFAULT_MIN_INK})",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=nova.RENDER_TIMEOUT,
        help=f"seconds the engine may take for one file (default {nova.RENDER_TIMEOUT:.0f})",
    )
    parser.add_argument("--limit", type=int, help="stop after this many files (for a sample run)")
    parser.add_argument(
        "--workers",
        type=int,
        default=1,
        help="render in this many processes, one engine (and one port) each",
    )
    parser.add_argument(
        "--restart-every",
        type=int,
        default=1,
        metavar="N",
        help="reuse one engine for N files (0 for the whole run). Only the first render "
        f"of an engine session can be trusted, so the default of 1 is the safe one.",
    )
    parser.add_argument("--shard", default=None, help=argparse.SUPPRESS)
    parser.add_argument("--worker-index", type=int, default=0, help=argparse.SUPPRESS)
    return parser


def worker(argv: "list[str] | None" = None) -> int:
    """Render one shard of the sweep in this process."""

    args = build_parser().parse_args(argv)

    pattern = "**/*.jt" if args.recursive else "*.jt"
    jobs: "list[tuple[Path, Path]]" = []
    for jt in sorted(args.directory.glob(pattern)):
        folder = args.out if args.out is not None else jt.parent
        jobs.append((jt, folder / (jt.stem + SUFFIX + ".png")))
    if args.limit:
        # Cut the full list first, so --limit means the same thing no matter how
        # many workers share it.
        jobs = jobs[: args.limit]
    if args.shard:
        index, count = (int(part) for part in args.shard.split("/"))
        jobs = jobs[index::count]
    if not jobs:
        print(f"nova: no .jt files under {args.directory}", file=sys.stderr)
        return 2

    log = args.log
    if log is not None and args.worker_index:
        log = log.with_name(f"{log.stem}-{args.worker_index}{log.suffix}")
    try:
        server: "nova.RemoteServer | nova.CycledEngine" = nova.connect(
            server=args.server,
            engine=args.engine,
            host=args.host,
            # One engine per worker: they all bind the same launcher, so each
            # takes the next port.
            port=args.port + args.worker_index,
            log=log,
            every=args.restart_every,
        )
    except nova.NovaError as exc:
        print(f"nova: {exc}", file=sys.stderr)
        return 2

    mode = (
        f"a fresh engine every {args.restart_every} file(s)"
        if args.restart_every
        else "one engine for the whole run"
    )
    print(
        f"nova: {len(jobs)} file(s) under {args.directory}, {mode}"
        + (f", {args.resolution}" if args.resolution != nova.DEFAULT_RESOLUTION else ""),
        file=sys.stderr,
        flush=True,
    )

    totals = Totals()
    started = time.time()
    try:
        sweep(
            jobs,
            server,
            totals,
            camera=args.camera,
            resolution=args.resolution,
            min_ink=args.min_ink,
            timeout=args.timeout,
        )
    finally:
        totals.seconds = time.time() - started
        server.close()
    print(totals.describe(), file=sys.stderr, flush=True)
    return 0 if totals.failed == 0 else 1


def fan_out(argv: "list[str]", workers: int) -> int:
    """Split the file list over ``--workers`` processes, one engine each.

    The option itself is dropped from what each worker gets, so a worker never
    forks again; every worker takes every ``--workers``-th file of the sorted
    list, which is a stable split because a worker skips finished pictures the
    same way. The engine cannot be shared between them — one request at a time
    by design — so each worker binds its own port and writes its own log.
    """

    keep: "list[str]" = []
    skip_next = False
    for part in argv:
        if skip_next:
            skip_next = False
            continue
        if part == "--workers":
            skip_next = True
            continue
        if part.startswith("--workers="):
            continue
        keep.append(part)
    jobs = [
        subprocess.Popen(
            [
                sys.executable,
                str(Path(__file__).resolve()),
                *keep,
                "--shard",
                f"{index}/{workers}",
                "--worker-index",
                str(index),
            ]
        )
        for index in range(workers)
    ]
    code = 0
    for job in jobs:
        if job.wait() != 0:
            code = 1
    return code


def main(argv: "list[str] | None" = None) -> int:
    """Run the sweep, in this process or across ``--workers`` of them."""

    argv = list(sys.argv[1:] if argv is None else argv)
    args = build_parser().parse_args(argv)
    if args.workers > 1:
        return fan_out(argv, args.workers)
    return worker(argv)


if __name__ == "__main__":
    sys.exit(main())
