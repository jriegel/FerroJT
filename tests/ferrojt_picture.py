"""Render one full HD picture per JT file with FerroJT and Open3D.

This is the batch cousin of ``tests/test_visual.py``: instead of comparing a
handful of samples with a committed reference, it walks a directory of JT files
and writes a picture per file, so a whole CAD corpus can be looked at as a wall
of images. The picture is named after the file with ``_FerroJT`` appended, so
``fmsr_1234----.jt`` becomes ``fmsr_1234----_FerroJT.png`` and never collides
with the pictures another tool may have written next to it.

The picture is produced the way the regression pictures are: the file is read by
FerroJT, exported to glTF (the materials of the file survive, so the colour of a
part is part of the picture), and drawn by an Open3D offscreen renderer with a
fixed isometric view direction, a fit-all camera and a white background. Nothing
about the camera depends on the file, so two runs of one file give the same
picture and the pictures of two files can be compared with each other.

By default a file is opened with the layer filter its own viewer would select —
``ACTIVELAYERFILTER::`` when it names a declared filter, else the first name
from the *preferred filter list* that the file declares (built-in:
``FINAL_PART``, overridable with ``--prefer-layer-filter NAME``, repeatable),
otherwise the first declared one — which is what Siemens JT2Go shows for a
Teamcenter export, and the same default ``ferrojt convert`` applies.
``--all-layers`` draws every part the
file holds, ``--layer-filter NAME`` picks a named one, and ``--no-file-filter``
applies only the file's own ``ACTIVELAYERFILTER::`` (no filter at all when it
names nothing it can honour). One fallback is added for pictures: when the
filter the file itself selects hides *every* triangle but the file does carry
triangles, the picture is drawn unfiltered (logged as ``-> all layers``),
because both the JT2Go and the Nova oracle draw those files fully.

A file that already has a picture is skipped, which makes a big run resumable:
start it again after an interruption and only the missing pictures are written. A
frame that came back blank is *not* written, so the next run retries that file.

The Open3D quirks are inherited from ``test_visual.py`` and are the reason for
three parts of this module: one renderer per process (a second Vulkan engine in
one process aborts), the frame loop in :func:`shoot` (a frame can come back all
zero — always the first one and later ones at random), and
:func:`render_jt_fresh`, which asks a process that has never drawn a big mesh,
because the colour pass of a ~1M triangle merge returns blank frames far more
often.

::

    python tests/ferrojt_picture.py C:\\Data\\CORPUS              # one picture per JT file
    python tests/ferrojt_picture.py C:\\Data\\CORPUS --workers 4  # four renderer processes
    python tests/ferrojt_picture.py part.jt --out C:\\tmp\\pics --force
    python tests/ferrojt_picture.py C:\\Data\\CORPUS --all-layers --limit 20
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

import ferrojt

try:  # Open3D is an optional extra: without it the tool refuses to run.
    import numpy as np
    import open3d as o3d
except ImportError:  # pragma: no cover - depends on the environment
    np = None  # type: ignore[assignment]
    o3d = None  # type: ignore[assignment]

# --- the picture ------------------------------------------------------------

#: Full HD: the picture is 1920 x 1080 unless ``--size`` says otherwise.
WIDTH = 1920
HEIGHT = 1080
#: Vertical field of view of the fit-all camera.
FOV_DEG = 30.0
#: The classic isometric direction: looking at a corner of the unit cube.
VIEW_DIRECTION = np.array([1.0, 1.0, 1.0]) if np is not None else None
#: World up, which is the Z axis of a JT file. A numpy array because the camera
#: call wants nested lists.
UP = np.array([0.0, 0.0, 1.0]) if np is not None else None
#: Extra room around the model so edges are not flush with the frame. The
#: projection fit below is exact, so this is the actual padding multiplier:
#: 1.05 leaves a five percent white frame around the widest corner.
MARGIN = float(os.environ.get("FERROJT_PICTURE_MARGIN", "1.05"))
#: Opaque white background, so a part that produced no geometry is visible.
BACKGROUND = [1.0, 1.0, 1.0, 1.0]

#: Suffix every picture gets, so it never overwrites a foreign picture.
SUFFIX = "_FerroJT"

#: Frames :func:`shoot` renders before it calls a view blank. A blank frame is
#: not limited to the first one, and for the merged mesh of a big CAD file the
#: colour pass comes back all zero for a large share of the frames — the depth
#: pass still holds the geometry, so nothing failed to rasterise.
MAX_FRAMES = int(os.environ.get("FERROJT_VISUAL_FRAMES", "32"))
#: The brightest value a real frame can be missing: the white background measures
#: 255 somewhere, while a blank frame is zero everywhere.
FRAME_MIN = 200.0
#: How bright the border of a frame has to be. The background fills the frame, so
#: a frame with a dark border strip was only half drawn — the failure mode a
#: plain brightness test cannot see, because a half drawn frame still has a bright
#: background somewhere.
FRAME_BORDER = 120.0
#: How much of the border may fall below :data:`FRAME_BORDER`. A median test let
#: a frame that was black over 47 % of its pixels through (the dark half stopped
#: just short of half the border), so the border is judged by fraction instead.
#: The fraction tolerated 1 % while the camera fit was an approximation; with the
#: exact fit every model keeps a five percent white margin, so no dark border
#: pixel is legitimate — a sweep still caught 104 of 9,302 frames with a stray
#: dark strip on one edge (a partly drawn frame the engine produced at random),
#: and those are now retried instead of written.
FRAME_BORDER_DARK = float(os.environ.get("FERROJT_PICTURE_BORDER_DARK", "0.0"))
#: Fresh processes :func:`render_jt_fresh` asks when the frames stayed blank.
FRESH_ATTEMPTS = int(os.environ.get("FERROJT_VISUAL_PROCESSES", "3"))
#: Seconds one fresh render process may take before it is given up on.
FRESH_TIMEOUT = 900

_render: "o3d.visualization.rendering.OffscreenRenderer | None" = None
_size = (WIDTH, HEIGHT)


# --- what to render ---------------------------------------------------------


def picture_path(jt: Path, out_dir: Path | None) -> Path:
    """The picture of ``jt``: its own name plus :data:`SUFFIX`."""
    folder = out_dir if out_dir is not None else jt.parent
    return folder / f"{jt.stem}{SUFFIX}.png"


def find_files(inputs: list[Path], recursive: bool) -> list[Path]:
    """Every JT file named by ``inputs``, in a stable order.

    A directory contributes the ``.jt`` files inside it (with ``--recursive`` its
    whole subtree), a file contributes itself.
    """
    files: list[Path] = []
    for item in inputs:
        if item.is_dir():
            pattern = "**/*.jt" if recursive else "*.jt"
            files.extend(item.glob(pattern))
        elif item.is_file():
            files.append(item)
        else:
            print(f"SKIP {item}: no such file or directory", file=sys.stderr)
    return sorted(set(files))


def model_for(jt: Path, args: argparse.Namespace) -> tuple["ferrojt.Model", str | None]:
    """The model of ``jt`` and the layer filter that was applied to it.

    ``--all-layers`` means no filter at all and ``--layer-filter`` is the
    caller's choice. Otherwise a JT file is opened with the filter its own viewer
    selects — :meth:`JtFile.default_layer_filter <ferrojt.JtFile.default_layer_filter>`:
    the active one when it names a declared filter, else the first name of the
    *preferred filter list* the file declares (built-in ``FINAL_PART``,
    overridden by ``--prefer-layer-filter``, otherwise the **first
    declared** one, the lowest ``LAYERFILTERnnn::`` number. That is the rule of
    ``LayerInfo::default_filter`` in the library, of ``ferrojt convert``, of
    ``ferrojt-viewer`` and of Siemens JT2Go, so the picture matches what the
    JT2Go and Nova columns of ``compare_html`` show. ``--no-file-filter`` keeps
    the stricter export rule: the active filter only, no filter at all when the
    file names none it can honour. The file view is also how the model arrives,
    so a file is read once rather than twice.

    One fallback the tool adds over the library rule: when the filter the file
    itself selects hides *every* triangle but the file does carry triangles, the
    picture is drawn unfiltered and the note ``-> all layers`` is appended to the
    filter name. Both JT2Go and the Nova engine draw those files fully — empty
    by their own default filter, mostly Teamcenter exports whose slot 000 is
    ``Additional Publications`` or ``DAI_MASS_PROPERTIES`` — and a wall of blank
    pictures says nothing, while an explicit ``--layer-filter`` stays honoured
    exactly as asked.
    """
    if jt.suffix.lower() == ".jt" and not args.all_layers:
        source = ferrojt.JtFile(str(jt))
        if source.open():
            active = source.active_layer_filter()
            preferred = list(args.prefer_layer_filter) or None
            if args.no_file_filter:
                own = active
            else:
                own = source.default_layer_filter(preferred=preferred)
            name = args.layer_filter or own
            model = source.model(layer_filter=name, all_layers=args.all_layers)
            if args.layer_filter is None and model.triangle_count == 0:
                unfiltered = source.model(all_layers=True)
                if unfiltered.triangle_count > 0:
                    return unfiltered, f"{name or 'no filter'} -> all layers"
            return model, name
    return (
        ferrojt.open(str(jt), layer_filter=args.layer_filter, all_layers=args.all_layers),
        args.layer_filter,
    )


def export_glb(jt: Path, work_dir: Path, model: "ferrojt.Model") -> Path:
    """Write the glTF export of ``jt`` into ``work_dir`` and return it."""
    glb = work_dir / f"{jt.stem}.glb"
    model.save(str(glb), "glb")
    return glb


# --- the renderer -----------------------------------------------------------


def get_renderer() -> "o3d.visualization.rendering.OffscreenRenderer":
    """The one offscreen renderer of this process, created on first use.

    Open3D releases its Vulkan materials lazily, so a second renderer in the same
    process aborts the engine; every picture of a process is drawn by this one
    instance. Screen-space ambient occlusion is off because for a mesh of about a
    million triangles it makes the colour pass return an all-zero frame while the
    depth pass still holds the geometry.
    """
    global _render
    if _render is None:
        o3d.utility.set_verbosity_level(o3d.utility.VerbosityLevel.Error)
        _render = o3d.visualization.rendering.OffscreenRenderer(*_size)
        _render.scene.set_background(BACKGROUND)
        _render.scene.set_lighting(_render.scene.LightingProfile.NO_SHADOWS, [0.0, 0.0, 0.0])
        _render.scene.view.set_ambient_occlusion(False)
    return _render


def fit_camera(
    render: "o3d.visualization.rendering.OffscreenRenderer",
    box: "o3d.geometry.AxisAlignedBoundingBox",
) -> None:
    """Place the camera so that the whole bounding box fills the frame.

    The part is fitted by its projection rather than by a sphere around it: a
    sphere fit would leave an elongated part at a third of the frame, which is
    unreadable in a wall of pictures. The distance is exact under perspective —
    for every corner of the box, the eye distance that keeps that corner inside
    the frame is its depth offset along the view axis plus its off-axis extent
    over the tangent of the half field of view, and the widest corner wins. A
    distance taken from the *spans* alone (as this fit once did) ignores that a
    near corner projects larger than a far one, and silhouettes then ran over
    the border, where :func:`frame_is_real` reads them as a half drawn frame.
    """
    center = np.asarray(box.get_center(), dtype=np.float64)
    half = np.asarray(box.get_extent(), dtype=np.float64) / 2.0
    if not np.all(np.isfinite(half)) or not np.any(half > 0.0):  # an empty mesh still gets a frame
        half = np.array([0.5, 0.5, 0.5])
    direction = np.asarray(VIEW_DIRECTION, dtype=np.float64)
    direction /= np.linalg.norm(direction)
    forward = -direction  # the camera looks from the eye towards the centre
    right = np.cross(np.asarray(UP, dtype=np.float64), forward)
    right /= np.linalg.norm(right)
    up = np.cross(forward, right)
    offsets = np.stack(
        [half * np.array([sx, sy, sz]) for sx in (-1.0, 1.0)
         for sy in (-1.0, 1.0) for sz in (-1.0, 1.0)]
    )
    along = offsets @ direction  # how far a corner sits towards the eye
    tan_v = float(np.tan(np.radians(FOV_DEG / 2.0)))
    tan_h = tan_v * (_size[0] / _size[1])
    lateral = np.maximum(np.abs(offsets @ up) / tan_v, np.abs(offsets @ right) / tan_h)
    distance = float((along + lateral).max())
    distance = max(distance, 1e-3) * MARGIN
    eye = center + direction * distance
    render.setup_camera(FOV_DEG, center.tolist(), eye.tolist(), UP.tolist())


def frame_is_real(image: "np.ndarray") -> bool:
    """Whether ``image`` is a picture rather than a frame the engine left empty.

    Two things go wrong and both look like a picture at first sight: the whole
    frame can come back zero, and a frame can be drawn only partly — a big mesh
    can leave half of it dark while the lit background elsewhere still measures
    over :data:`FRAME_MIN`. The background of a real frame fills the border, so
    the border is what is checked, and it is checked as a *fraction*: the median
    of a border that is dark on 49 % of its pixels still reads bright, and such
    a half drawn frame was written as a picture. With the exact camera fit the
    fraction is zero: a correctly framed model never reaches the border.
    """
    array = np.asarray(image)
    if array.size == 0 or int(array[..., :3].max()) < FRAME_MIN:
        return False
    rgb = array[..., :3]
    border = np.concatenate([rgb[0], rgb[-1], rgb[:, 0], rgb[:, -1]])
    dark = (border.min(axis=1) < FRAME_BORDER).mean()
    return float(dark) <= FRAME_BORDER_DARK


def shoot(render: "o3d.visualization.rendering.OffscreenRenderer", budget: int = MAX_FRAMES) -> "np.ndarray":
    """Render frames until one is a real picture; a blank frame is all zero.

    ``budget`` is the number of frames: big meshes need far more of them before
    the colour pass lets one through (see :func:`frame_budget`).
    """
    image = np.zeros((0, 0, 3), dtype=np.uint8)
    for _ in range(budget):
        image = np.asarray(render.render_to_image())
        if frame_is_real(image):
            break
    return np.ascontiguousarray(image[..., :3], dtype=np.uint8)


def frame_budget(triangles: int) -> int:
    """Frames :func:`shoot` may spend on a mesh of ``triangles`` triangles.

    A small part lands in a real frame within the first frames, but the colour
    pass of a merged assembly of millions of triangles keeps returning blank or
    half-drawn frames for a long stretch — the 225 MB corpus file (one mesh,
    4.2M triangles) needed about 150 frames before one came through, while 32
    never do. The budget grows by :data:`MAX_FRAMES` per million triangles, so
    small files pay nothing extra and a monster gets a fair chance in its first
    process instead of burning the fresh-process fallbacks.
    """
    factor = max(1, -(-triangles // 1_000_000))  # ceil, without math.ceil
    return min(MAX_FRAMES * factor, 512)


def render_glb(glb: Path) -> "tuple[np.ndarray | None, int]":
    """Draw ``glb`` in this process; report the picture and the triangle count.

    ``read_triangle_model`` and ``add_model`` keep one material per primitive,
    which is what puts the colour of the file into the picture; the camera fits
    the bounding box of the whole scene, because the box of a single mesh would
    only cover one part of an assembly. A file whose export holds no mesh at all
    is reported as ``None`` rather than as a blank frame: no renderer, fresh or
    not, can draw an empty scene.
    """
    model = o3d.io.read_triangle_model(str(glb))
    if not model.meshes:
        return None, 0
    render = get_renderer()
    render.scene.clear_geometry()
    render.scene.add_model("model", model)
    fit_camera(render, render.scene.bounding_box)
    triangles = sum(len(info.mesh.triangles) for info in model.meshes)
    budget = frame_budget(triangles)
    image = shoot(render, budget)
    if not frame_is_real(image) and triangles:
        # One failure mode the plain frame loop cannot ride out is the engine's
        # multisampling: for some meshes the colour pass only ever returns zero
        # frames while MSAA is on (the depth pass rasterises just fine). Turning
        # antialiasing off makes frame 0 real again; do that as a second attempt
        # and put the sampler back so the next file is drawn with full quality.
        view = render.scene.view
        view.set_antialiasing(False, False)
        view.set_sample_count(1)
        image = shoot(render, budget)
        view.set_sample_count(0)
        view.set_antialiasing(True, True)
    return image, triangles


def draw(jt: Path, work_dir: Path, args: argparse.Namespace) -> "tuple[np.ndarray | None, str | None, int]":
    """Read ``jt``, draw it here, and report the filter used and the triangle count."""
    model, name = model_for(jt, args)
    image, triangles = render_glb(export_glb(jt, work_dir, model))
    return image, name, triangles


def render_jt_fresh(jt: Path, args: argparse.Namespace, budget: int = MAX_FRAMES) -> "np.ndarray | None":
    """The picture of ``jt`` from a process that has rendered nothing yet.

    The colour pass of a big merged mesh returns blank frames often enough that
    the frame loop alone does not always help, and one process cannot hold two
    renderers, so the ask goes to a fresh process. The filter options are passed
    through as the caller stated them, not as the filter :func:`model_for`
    resolved, so the child applies the same default filter and the same
    empty-filter fallback. ``budget`` is the frame budget the fresh process gets
    per :func:`frame_budget`, and the timeout scales with it — a mesh that needs
    160 frames at roughly two and a half seconds each must not be cut off at the
    default timeout. Returns ``None`` when no fresh process produced a frame
    that passed :func:`frame_is_real`.
    """
    timeout = max(FRESH_TIMEOUT, budget * 6)
    last: "np.ndarray | None" = None
    notes: list[str] = []
    for _ in range(FRESH_ATTEMPTS):
        step = [
            sys.executable,
            str(Path(__file__).resolve()),
            str(jt),
            "--size",
            f"{_size[0]}x{_size[1]}",
            "--once",
        ]
        if args.layer_filter:
            step += ["--layer-filter", args.layer_filter]
        if args.all_layers:
            step += ["--all-layers"]
        if args.no_file_filter:
            step += ["--no-file-filter"]
        with tempfile.TemporaryDirectory() as scratch:
            picture = Path(scratch) / "frame.png"
            step += ["--once-out", str(picture)]
            done = subprocess.run(
                step,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
                env={**os.environ, "FERROJT_VISUAL_FRAMES": str(budget)},
            )
            if picture.is_file():
                last = np.ascontiguousarray(np.asarray(o3d.io.read_image(str(picture)))[..., :3])
                if frame_is_real(last):
                    return last
            elif done.returncode not in (0, 1):
                # The child refused the picture on purpose (rc 1) most of the
                # time, and its stderr is only the Vulkan banner then; anything
                # else is a crash worth reporting.
                notes.append(done.stderr.strip()[:200])
    if last is None and notes:
        raise RuntimeError(f"no fresh process produced a picture: {notes[-1]}")
    return last


def write_picture(path: Path, image: "np.ndarray") -> None:
    """Write ``image`` as PNG, creating the folder it belongs to."""
    path.parent.mkdir(parents=True, exist_ok=True)
    if not o3d.io.write_image(str(path), o3d.geometry.Image(image)):
        raise RuntimeError(f"open3d could not write {path}")


# --- the batch --------------------------------------------------------------


@dataclass
class Totals:
    """What a run did, printed at the end."""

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


def render_one(
    jt: Path,
    out: Path,
    work_dir: Path,
    args: argparse.Namespace,
    totals: Totals,
) -> None:
    """Draw one file and write its picture unless the frame stayed blank."""
    started = time.time()
    image, name, triangles = draw(jt, work_dir, args)
    if image is None:
        # The file holds no mesh at all: nothing to draw, and no fresh process
        # would do better. Leave it without a picture so a later run retries it,
        # and drop a picture an earlier (different) run left behind, which under
        # the current options would be a lie.
        totals.blank += 1
        out.unlink(missing_ok=True)
        print(f"BLANK {jt} (no geometry, {time.time() - started:.1f} s)", file=sys.stderr)
        return
    if not frame_is_real(image):
        # A blank frame is never a picture worth keeping: ask a fresh process,
        # and if that stays blank too leave the file without a picture so that a
        # resume of the run tries it again.
        image = render_jt_fresh(jt, args, frame_budget(triangles))
    if image is None or not frame_is_real(image):
        totals.blank += 1
        out.unlink(missing_ok=True)
        print(f"BLANK {jt} ({time.time() - started:.1f} s)", file=sys.stderr)
        return
    write_picture(out, image)
    totals.written += 1
    note = f" [layer filter: {name}]" if name else ""
    print(f"WROTE {out} ({image.shape[1]}x{image.shape[0]}, "
          f"{time.time() - started:.1f} s){note}", flush=True)


def parse_size(text: str) -> tuple[int, int]:
    """``1920x1080`` as a pair, so ``--size`` can change the picture."""
    width, _, height = text.partition("x")
    if not height:
        raise SystemExit(f"--size needs WxH, got {text!r}")
    return int(width), int(height)


def add_common(parser: argparse.ArgumentParser) -> None:
    """The options both the batch and one worker understand."""
    parser.add_argument("inputs", nargs="*", type=Path, help="JT files or directories")
    parser.add_argument("--out", type=Path, default=None, help="picture folder")
    parser.add_argument("--size", default=f"{WIDTH}x{HEIGHT}", help="picture size WxH")
    parser.add_argument("-r", "--recursive", action="store_true", help="walk subfolders")
    parser.add_argument("--limit", type=int, default=0, help="stop after N files")
    parser.add_argument("--force", action="store_true", help="redo existing pictures")
    parser.add_argument("--layer-filter", default=None, metavar="NAME",
                        help="open every file with this layer filter")
    parser.add_argument("--all-layers", action="store_true",
                        help="draw every part, ignoring the filters of the file")
    parser.add_argument("--no-file-filter", action="store_true",
                        help="do not fall back to the preferred/declared filter")
    parser.add_argument("--prefer-layer-filter", action="append", default=[], metavar="NAME",
                        help="preferred filter names used when ACTIVELAYERFILTER:: is "
                             "empty, in priority order (repeatable; replaces the "
                             "built-in FINAL_PART)")
    parser.add_argument("--once", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--once-out", type=Path, default=None, help=argparse.SUPPRESS)
    parser.add_argument("--shard", default=None, help=argparse.SUPPRESS)


def worker(argv: list[str] | None = None) -> int:
    """Render the files this process was given, sharing one renderer."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_common(parser)
    args = parser.parse_args(argv)

    global _size
    _size = parse_size(args.size)

    files = find_files(args.inputs, args.recursive)
    if args.limit:
        # Cut the full list first, so ``--limit`` means the same thing no matter
        # how many workers share it.
        files = files[: args.limit]
    if args.shard:
        index, count = (int(part) for part in args.shard.split("/"))
        files = files[index::count]

    if args.once:
        # One file to the path the caller asked for: the fresh-process entry point.
        if len(files) != 1 or args.once_out is None:
            print("--once needs exactly one file and --once-out", file=sys.stderr)
            return 2
        with tempfile.TemporaryDirectory() as scratch:
            image, *_ = draw(files[0], Path(scratch), args)
        if image is None or not frame_is_real(image):
            return 1
        write_picture(args.once_out, image)
        return 0

    totals = Totals()
    started = time.time()
    with tempfile.TemporaryDirectory() as scratch:
        work_dir = Path(scratch)
        for number, jt in enumerate(files, start=1):
            out = picture_path(jt, args.out)
            if out.is_file() and not args.force:
                totals.skipped += 1
                continue
            try:
                render_one(jt, out, work_dir, args, totals)
            except KeyboardInterrupt:
                raise
            except BaseException as error:  # noqa: BLE001 - a corpus has bad files
                # A Rust panic reaches Python as ferrojt.PanicException, which
                # does not derive from Exception, so sweeping a corpus has to
                # catch everything to get past one unreadable file.
                totals.failed += 1
                print(f"FAIL {jt}: {type(error).__name__}: {error}", file=sys.stderr)
            if number % 100 == 0:
                print(f"... {number}/{len(files)}: {totals.describe()}", flush=True)
    totals.seconds = time.time() - started
    print(totals.describe(), flush=True)
    # A blank is a property of the file (no geometry, or a filter that legitimately
    # hides everything), not a failure of the run: only exceptions fail it. The
    # summary counts every kind, and a rerun retries what stayed unwritten.
    return 0 if totals.failed == 0 else 1


def fan_out(argv: list[str], workers: int) -> int:
    """Split the file list over ``--workers`` processes, one renderer each.

    The option itself is dropped from what each worker gets, so a worker never
    forks again; every worker takes every ``--workers``-th file of the sorted
    list, which is a stable split because a worker skips finished pictures the
    same way.
    """
    keep: list[str] = []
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
            [sys.executable, str(Path(__file__).resolve()), *keep, "--shard", f"{index}/{workers}"]
        )
        for index in range(workers)
    ]
    code = 0
    for job in jobs:
        code |= 0 if job.wait() == 0 else 1
    return code


def main(argv: list[str] | None = None) -> int:
    """Run the batch, in this process or across ``--workers`` of them."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_common(parser)
    parser.add_argument("--workers", type=int, default=1,
                        help="render in this many processes (Open3D allows one renderer each)")
    args = parser.parse_args(argv)

    if o3d is None:
        print("open3d is not installed: pip install open3d", file=sys.stderr)
        return 2
    if not args.inputs:
        print("name a JT file or a directory", file=sys.stderr)
        return 2
    if args.once:
        return worker(argv)
    if args.workers > 1:
        return fan_out(argv if argv is not None else sys.argv[1:], args.workers)
    return worker(argv)


if __name__ == "__main__":
    if np is None:
        print("open3d is not installed: pip install open3d", file=sys.stderr)
        raise SystemExit(2)
    raise SystemExit(main())
