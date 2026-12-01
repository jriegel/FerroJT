"""Render a JT file with the JT Snapshot Engine (the Uber/NOVO renderer) and measure it.

The third pair of eyes next to ``tests/jt2go_picture.py``: an installed
``C:\\Tools\\JTSnapshotEngine`` renders a ``.jt`` to a PNG through the Uber engine,
and this script measures what that picture really holds exactly the way the
JT2Go oracle does — the ink of the picture against the backdrop read from its
corners.

The engine is driven through its **server** runner: ``start-server.cmd`` keeps one
render session alive and answers one ``/render`` per call, so the script can start
it, wait for ``/health``, serve as many renders as needed and take it down again.
A server that is already running can be attached to with
``--server http://host:port``; then the script never shuts it down.

One caveat costs the speed the server runner was meant to buy: **only the first
render of a session shows the file it was asked for.** Asked for a second one, the
engine either keeps the scene of the first or loads a partial one, and it says
nothing about it — over ten corpus files, the nine later renders were all wrong and
none of them looked wrong. Waiting 30 or 60 s before the render does not help, and
neither does rendering the file again, so it is not a race that settles.
:class:`CycledEngine` therefore replaces the server after every file (about 4.5 s
per file, against about 1 s on a warm session); ``--restart-every`` and ``every=0``
relax that for whoever wants the speed back and accepts the risk.

Run it directly::

    .\\.venv\\Scripts\\python.exe tests\\nova_snapshot.py data\\ExampleFiles\\example_block_jt9.5.jt
    .\\.venv\\Scripts\\python.exe tests\\nova_snapshot.py data\\ExampleFiles\\*.jt --out target\\_nova_out
    .\\.venv\\Scripts\\python.exe tests\\nova_snapshot.py part.jt --server http://127.0.0.1:8787

The resumable sweep of a whole directory lives in ``tests/nova_batch.py``.

Exit code: 0 when every file drew geometry, 1 when one of them did not, 2 when
the engine itself could not be used.
"""

from __future__ import annotations

import argparse
import glob
import hashlib
import json
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import jt2go_picture as jt2go  # noqa: E402

# --------------------------------------------------------------------------- #
# configuration
# --------------------------------------------------------------------------- #

#: where the engine lives when nothing is configured
DEFAULT_ENGINE_GLOBS = [
    r"C:\Tools\JTSnapshotEngine",
    r"C:\repos\JTSnapshotEngine",
]

#: the server launcher inside the engine directory
SERVER_SCRIPT = "start-server.cmd"

DEFAULT_HOST = "127.0.0.1"
DEFAULT_PORT = 8787

#: the camera preset of the engine; ``front`` is its own default as well
DEFAULT_CAMERA = "front"

#: full HD, like the other two oracles measure
DEFAULT_RESOLUTION = "1920x1080"

#: how long the server may take to answer ``/health``
STARTUP_TIMEOUT = 120.0

#: how long one ``/render`` may take. Assemblies of an export corpus need
#: minutes; a wedged engine still has to hand the sweep back.
RENDER_TIMEOUT = 600.0

#: a file with less ink than this drew nothing; shared with the JT2Go oracle
DEFAULT_MIN_INK = jt2go.DEFAULT_MIN_INK


class NovaError(RuntimeError):
    """The engine could not be found, started, or made to answer."""


class EngineUnreachable(NovaError):
    """The transport failed — the engine hung, died, or lost its port.

    Kept apart from a plain :class:`NovaError`, which means the engine answered
    and refused *the file*. A sweep restarts the engine on this one and counts
    the other as a failure of that single file.
    """


# --------------------------------------------------------------------------- #
# finding and reaching the engine
# --------------------------------------------------------------------------- #


def find_engine(explicit: str | None = None) -> Path:
    """The engine directory, or a :class:`NovaError` when it is not installed."""

    if explicit:
        found: list[Path] = [Path(explicit)]
    else:
        found = [Path(match) for pattern in DEFAULT_ENGINE_GLOBS for match in glob.glob(pattern)]
    for root in sorted(found):
        if (root / SERVER_SCRIPT).is_file():
            return root
    raise NovaError(
        "no JT Snapshot Engine: install it under C:\\Tools\\JTSnapshotEngine "
        "or point --engine at it"
    )


def server_url(host: str, port: int) -> str:
    """The base URL of an engine server."""

    return f"http://{host}:{port}"


def _get(url: str, params: "dict[str, str] | None", timeout: float) -> dict:
    """A GET whose answer is parsed JSON; every route of the engine answers JSON."""

    route = url.split("?")[0]
    if params is not None:
        url = f"{url}?{urllib.parse.urlencode(params)}"
    try:
        with urllib.request.urlopen(url, timeout=timeout) as response:
            body = response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as exc:  # 400 / 500: the reason sits in the body
        detail = exc.read().decode("utf-8", "replace").strip()
        try:
            detail = str(json.loads(detail).get("error", detail))
        except ValueError:
            pass
        raise NovaError(f"{route}: {detail or f'HTTP {exc.code}'}") from exc
    except urllib.error.URLError as exc:
        raise EngineUnreachable(f"{route}: {exc.reason}") from exc
    except (TimeoutError, OSError) as exc:
        raise EngineUnreachable(f"{route}: no answer within {timeout:.0f} s") from exc
    try:
        return json.loads(body)
    except ValueError as exc:
        raise NovaError(f"{route}: not JSON: {body[:200]!r}") from exc


def health(base: str, timeout: float = 10.0) -> bool:
    """Whether a server answers ``/health`` at all."""

    try:
        _get(f"{base}/health", None, timeout)
    except NovaError:
        return False
    return True


def render(
    base: str,
    jt: Path,
    picture: Path,
    *,
    camera: str = DEFAULT_CAMERA,
    resolution: str = DEFAULT_RESOLUTION,
    timeout: float = RENDER_TIMEOUT,
) -> dict:
    """Ask a running server for one picture; ``picture`` is where it must land.

    The engine writes the file itself, so the caller only has to measure it
    afterwards. A refused file answers with an ``error`` in JSON; a wedged or
    crashed engine answers nothing, which becomes a :class:`NovaError` naming the
    timeout or the connection problem.
    """

    return _get(
        f"{base}/render",
        {
            "input": str(jt.resolve()),
            "output": str(picture.resolve()),
            "camera": camera,
            "resolution": resolution,
        },
        timeout,
    )


# --------------------------------------------------------------------------- #
# the server side of a render
# --------------------------------------------------------------------------- #


class RemoteServer:
    """The render half of :class:`Engine` for a server this script did not start."""

    def __init__(self, base: str) -> None:
        self.base = base

    def render(
        self,
        jt: Path,
        picture: Path,
        *,
        camera: str = DEFAULT_CAMERA,
        resolution: str = DEFAULT_RESOLUTION,
        timeout: float = RENDER_TIMEOUT,
    ) -> dict:
        return render(
            self.base,
            jt,
            picture,
            camera=camera,
            resolution=resolution,
            timeout=timeout,
        )

    def restart(self) -> None:
        """Not ours to restart — say so rather than pretend."""

        raise NovaError(f"{self.base} was started elsewhere; restart it and run again")

    def close(self) -> None:
        """Same: this script did not start it, so it does not stop it."""

        pass


class Engine:
    """One engine server, started once and reused for every file of a sweep."""

    def __init__(
        self,
        *,
        engine: "str | None" = None,
        host: str = DEFAULT_HOST,
        port: int = DEFAULT_PORT,
        log: "Path | None" = None,
    ) -> None:
        self.root = find_engine(engine)
        self.host = host
        self.port = port
        self.base = server_url(host, port)
        self.log = log
        self.process: "subprocess.Popen | None" = None
        self._handle = None

    def start(self, *, timeout: float = STARTUP_TIMEOUT) -> None:
        """Launch ``start-server.cmd`` and wait until ``/health`` answers."""

        if health(self.base, timeout=5.0):
            raise NovaError(f"{self.base} already serves; use --server to reuse it")
        if self.log is not None:
            self.log.parent.mkdir(parents=True, exist_ok=True)
            # Append: a sweep that cycles the engine per file writes every cycle's
            # log into the same file, separated so a wedged file can be found.
            self._handle = self.log.open("a", encoding="utf-8", errors="replace")
        launcher = str(self.root / SERVER_SCRIPT)
        if self._handle is not None:
            self._handle.write(f"\n=== {launcher} --host {self.host} --port {self.port} ===\n")
            self._handle.flush()
        started = time.time()
        self.process = subprocess.Popen(
            ["cmd.exe", "/c", "call", launcher, "--host", self.host, "--port", str(self.port)],
            cwd=str(self.root),
            stdin=subprocess.DEVNULL,
            stdout=self._handle or subprocess.DEVNULL,
            stderr=subprocess.STDOUT if self._handle else subprocess.DEVNULL,
        )
        while time.time() - started < timeout:
            dead = self.process.poll()
            if dead is not None:
                where = f" (see {self.log})" if self.log else ""
                raise NovaError(f"the engine server exited with {dead}{where}")
            if health(self.base, timeout=5.0):
                return
            time.sleep(1.0)
        self.close()
        raise NovaError(f"the engine server did not answer /health within {timeout:.0f} s")

    def restart(self, *, timeout: float = STARTUP_TIMEOUT) -> None:
        """Bring a fresh server up after a wedged or crashed one."""

        self.close()
        self.start(timeout=timeout)

    def render(
        self,
        jt: Path,
        picture: Path,
        *,
        camera: str = DEFAULT_CAMERA,
        resolution: str = DEFAULT_RESOLUTION,
        timeout: float = RENDER_TIMEOUT,
    ) -> dict:
        """Render through this server, starting it if need be."""

        if self.process is None:
            self.start()
        return render(
            self.base,
            jt,
            picture,
            camera=camera,
            resolution=resolution,
            timeout=timeout,
        )

    def close(self) -> None:
        """Take the server down again, its java child included."""

        if self.process is not None:
            if self.process.poll() is None:
                # ``cmd /c call start-server.cmd`` owns a java child, and that
                # one owns the Uber engine; a plain terminate would leave both
                # behind to hold the port on the next run.
                subprocess.run(
                    ["taskkill.exe", "/PID", str(self.process.pid), "/T", "/F"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    check=False,
                )
                try:
                    self.process.wait(timeout=30)
                except subprocess.TimeoutExpired:
                    self.process.kill()
            self.process = None
        if self._handle is not None:
            self._handle.close()
            self._handle = None

    def __enter__(self) -> "Engine":
        self.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


class CycledEngine:
    """An :class:`Engine` replaced after every ``every`` renders (the default: one per file).

    A warm session cannot be trusted with a second file. The engine never clears
    its scene and only the *first* ``openFile`` of a session takes: measured over
    ten corpus files, nine of the nine later renders came out wrong — the picture
    of the file before it, or a half-loaded scene — and none of them looked wrong.
    Neither waiting before the render (30 s, 60 s) nor rendering the file again
    helped; the state is stable, not a race. So a sweep that wants correct pictures
    pays about 4.5 s per file for a fresh engine instead of about 1 s on a warm one,
    and ``tests/nova_batch.py --workers`` buys that time back.

    ``every=0`` keeps a single session for the whole run — faster, and the frames
    are then only as good as the guard in :func:`draw_guarded` can make them.
    """

    def __init__(
        self,
        *,
        engine: "str | None" = None,
        host: str = DEFAULT_HOST,
        port: int = DEFAULT_PORT,
        log: "Path | None" = None,
        every: int = 1,
    ) -> None:
        root = find_engine(engine)  # fail here rather than on the first render
        self._factory = lambda: Engine(engine=str(root), host=host, port=port, log=log)
        self.every = every
        self.base = server_url(host, port)
        self.engine: "Engine | None" = None
        self.served = 0
        self.restarts = 0

    def _current(self) -> Engine:
        if self.engine is None:
            self.engine = self._factory()
            self.engine.start()
            self.served = 0
        return self.engine

    def render(
        self,
        jt: Path,
        picture: Path,
        *,
        camera: str = DEFAULT_CAMERA,
        resolution: str = DEFAULT_RESOLUTION,
        timeout: float = RENDER_TIMEOUT,
    ) -> dict:
        """Render one file, then retire the engine if its single trustworthy frame is spent."""

        engine = self._current()
        try:
            return engine.render(
                jt, picture, camera=camera, resolution=resolution, timeout=timeout
            )
        finally:
            self.served += 1
            if self.every and self.served >= self.every:
                self.restart()

    def restart(self) -> None:
        """Take the current engine down; the next render starts a fresh one."""

        if self.engine is not None:
            self.engine.close()
            self.engine = None
            self.restarts += 1

    def close(self) -> None:
        self.restart()

    def __enter__(self) -> "CycledEngine":
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


def connect(
    *,
    server: "str | None" = None,
    engine: "str | None" = None,
    host: str = DEFAULT_HOST,
    port: int = DEFAULT_PORT,
    log: "Path | None" = None,
    every: int = 1,
) -> "RemoteServer | CycledEngine":
    """What to render through: a server that is already up, or one we cycle ourselves.

    The started one is lazy — nothing is launched until the first render — so a
    sweep that turns out to skip every file never starts an engine at all.
    """

    if server:
        if not health(server):
            raise NovaError(f"nothing answers at {server}")
        return RemoteServer(server)
    return CycledEngine(engine=engine, host=host, port=port, log=log, every=every)


# --------------------------------------------------------------------------- #
# measuring and writing one picture
# --------------------------------------------------------------------------- #


def measure(picture: Path) -> dict:
    """How much of a rendered picture is geometry — the JT2Go oracle's metric."""

    raw, width, height = jt2go.load_png(picture)
    stats = jt2go.measure(raw, width, height)
    stats["width"] = width
    stats["height"] = height
    return stats


def digest(path: Path) -> str:
    """The MD5 of a file, in megabyte blocks.

    A sweep needs to tell two identical *pictures* apart: the same bytes exported
    twice is a genuine duplicate, while identical pictures from different bytes
    are the stale frame of the file before it (see :func:`draw`).
    """

    hasher = hashlib.md5()
    with path.open("rb") as handle:
        while block := handle.read(1 << 20):
            hasher.update(block)
    return hasher.hexdigest()


def draw(
    server: "RemoteServer | Engine | CycledEngine",
    jt: Path,
    picture: Path,
    *,
    camera: str = DEFAULT_CAMERA,
    resolution: str = DEFAULT_RESOLUTION,
    timeout: float = RENDER_TIMEOUT,
    min_ink: int = DEFAULT_MIN_INK,
    previous: "tuple[str, str] | None" = None,
) -> dict:
    """Render one file and measure it; ``picture`` only appears if it drew geometry.

    The engine writes wherever it is told, so the picture lands on a temporary
    name first and is renamed only when it really holds at least ``min_ink``
    pixels of geometry: a black frame (a hidden layer filter, no geometry) and a
    half-written frame from a timed-out render must both stay visibly missing,
    exactly as in the JT2Go sweep. The statistics are returned either way.

    ``previous`` is the ``(file digest, picture digest)`` pair of the render
    before this one, and it guards against a trap of this engine: it never clears
    its scene and never checks whether ``openFile`` worked, so a file it cannot
    read comes back as the picture of the file *before* it, byte for byte. When
    the pixels match that last picture but the bytes of this file do not match
    its bytes, the statistics carry ``"stale": True`` — and :func:`draw_guarded`
    gives the file one more try on a fresh engine, where a file it cannot read
    draws nothing instead.
    """

    picture.parent.mkdir(parents=True, exist_ok=True)
    work = picture.with_name(picture.stem + ".part.png")
    try:
        server.render(jt, work, camera=camera, resolution=resolution, timeout=timeout)
        if not work.is_file():
            raise NovaError("the engine reported success but wrote no picture")
        raw = work.read_bytes()
        stats = measure(work)
        stats["digest"] = hashlib.md5(raw).hexdigest()
        stats["stale"] = bool(
            previous is not None
            and stats["digest"] == previous[1]
            and digest(jt) != previous[0]
        )
        if int(stats["ink"]) >= min_ink:
            work.replace(picture)
        return stats
    finally:
        work.unlink(missing_ok=True)


def draw_guarded(
    server: "Engine | RemoteServer",
    jt: Path,
    picture: Path,
    *,
    camera: str = DEFAULT_CAMERA,
    resolution: str = DEFAULT_RESOLUTION,
    timeout: float = RENDER_TIMEOUT,
    min_ink: int = DEFAULT_MIN_INK,
    previous: "tuple[str, str] | None" = None,
) -> "tuple[dict, tuple[str, str]]":
    """:func:`draw` plus the stale-frame redraw.

    Returns the statistics and the ``(file digest, picture digest)`` pair the
    caller passes as ``previous`` for the next file. A suspect frame is thrown
    away and rendered again on a restarted engine — with an empty scene in front
    of it, a file the engine cannot read can only come back blank, which is what
    the sweep then counts as BLANK. When the server was started elsewhere it is
    not ours to restart, and the frame is kept with ``"stale": True`` still set.
    """

    stats = draw(
        server,
        jt,
        picture,
        camera=camera,
        resolution=resolution,
        timeout=timeout,
        min_ink=min_ink,
        previous=previous,
    )
    if stats["stale"]:
        try:
            server.restart()
        except NovaError:
            return stats, (digest(jt), str(stats["digest"]))
        picture.unlink(missing_ok=True)
        stats = draw(
            server,
            jt,
            picture,
            camera=camera,
            resolution=resolution,
            timeout=timeout,
            min_ink=min_ink,
        )
        stats["redrawn"] = True
    return stats, (digest(jt), str(stats["digest"]))


# --------------------------------------------------------------------------- #
# the one-shot tool
# --------------------------------------------------------------------------- #


def main(argv: "list[str] | None" = None) -> int:
    parser = argparse.ArgumentParser(
        description="Picture a JT with the JT Snapshot Engine and report its ink.",
    )
    parser.add_argument("inputs", nargs="+", type=Path, help="the .jt file(s) to render")
    parser.add_argument("--out", type=Path, help="where to write the PNG(s) (default: beside the .jt)")
    parser.add_argument("--suffix", default="_Nova", help="picture name suffix (default _Nova)")
    parser.add_argument("--engine", help="engine directory (default: C:\\Tools\\JTSnapshotEngine)")
    parser.add_argument("--server", help="base URL of an engine server already running")
    parser.add_argument("--host", default=DEFAULT_HOST, help="host to bind a started server to")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT, help="port to bind it to")
    parser.add_argument("--log", type=Path, help="keep the engine log here")
    parser.add_argument("--camera", default=DEFAULT_CAMERA, help="engine camera preset (default front)")
    parser.add_argument(
        "--resolution",
        default=DEFAULT_RESOLUTION,
        help=f"WIDTHxHEIGHT of the picture (default {DEFAULT_RESOLUTION})",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=RENDER_TIMEOUT,
        help=f"seconds one render may take (default {RENDER_TIMEOUT:.0f})",
    )
    parser.add_argument(
        "--min-ink",
        type=int,
        default=DEFAULT_MIN_INK,
        help=f"ink pixels a picture needs to count as drawn (default {DEFAULT_MIN_INK})",
    )
    parser.add_argument(
        "--restart-every",
        type=int,
        default=1,
        metavar="N",
        help="start a fresh engine after N files (0 keeps one session for all of them; "
        "only the first render of a session can be trusted)",
    )
    args = parser.parse_args(argv)

    try:
        server: "RemoteServer | CycledEngine" = connect(
            server=args.server,
            engine=args.engine,
            host=args.host,
            port=args.port,
            log=args.log,
            every=args.restart_every,
        )
    except NovaError as exc:
        print(f"nova: {exc}", file=sys.stderr)
        return 2

    failed = 0
    previous: "tuple[str, str] | None" = None
    try:
        for jt in args.inputs:
            picture = (args.out or jt.parent) / (jt.stem + args.suffix + ".png")
            started = time.time()
            try:
                stats, previous = draw_guarded(
                    server,
                    jt,
                    picture,
                    camera=args.camera,
                    resolution=args.resolution,
                    timeout=args.timeout,
                    min_ink=args.min_ink,
                    previous=previous,
                )
            except NovaError as exc:
                failed += 1
                print(f"FAIL {jt} ({exc})", file=sys.stderr, flush=True)
                continue
            ink = int(stats["ink"])
            took = time.time() - started
            note = " [redrawn on a fresh engine]" if stats.get("redrawn") else ""
            if stats["stale"]:
                failed += 1
                print(
                    f"STALE {jt} (the picture is identical to the previous file's — the "
                    f"engine may not have opened it){note}",
                    file=sys.stderr,
                    flush=True,
                )
                continue
            if ink < args.min_ink:
                failed += 1
                print(f"BLANK {jt} ({ink} ink px, {took:.1f} s){note}", file=sys.stderr, flush=True)
                continue
            print(
                f"WROTE {picture.name} ({stats['width']}x{stats['height']}, {ink} ink px, {took:.1f} s){note}",
                file=sys.stderr,
                flush=True,
            )
    finally:
        server.close()
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
