"""Train the wake word step by step. Each step is safe to start again.

uv run train.py samples               about 8 samples of the word, to listen to
uv run train.py voices --samples-ok   the training and test speech of synthetic voices
uv run train.py media                 about 48 hours of TV, music, speeches and podcasts
uv run train.py fit --out FILE        the model; add --session NAME for recorded clips

samples and voices use the credit of LiveKit. They read LIVEKIT_URL, LIVEKIT_API_KEY and
LIVEKIT_API_SECRET from the environment.
"""

import argparse
import asyncio
import copy
import hashlib
import logging
import multiprocessing
import os
import shutil
import subprocess
import sys
import tempfile
from collections import Counter, defaultdict
from collections.abc import Iterable, Sequence
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path
from typing import Any

import numpy as np

import clips

# Before onnxruntime loads, here and in child processes: it sends usage data to Microsoft.
os.environ["ORT_DISABLE_TELEMETRY"] = "1"

WAKE_WORD = "calcifer"
PRONUNCIATION = "K AE1 L S AH0 F ER0"
# The voice tool finds similar phrases only for words of its dictionary, and "calcifer" is
# not one of them. All words here are in the dictionary, else the tool leaves them out.
SIMILAR = [
    *("calcified", "calcify", "calcium", "calcite", "caliber", "caliper", "caliph"),
    *("calculator", "calendar", "Calvin", "cancel", "cancer", "capsule", "castle"),
    *("counselor", "chancellor", "Christopher", "conifer", "Jennifer", "Lucifer"),
    *("pacifier", "aquifer", "falsify", "classify", "sulfur", "golfer", "surfer"),
    *("decipher", "suffer", "call the surfer", "call Christopher", "call her"),
    *("Kelsey for her", "calls for", "also far", "Cal"),
]
# Clips for each split: the wake word, similar phrases, sentences.
CLIPS = {"train": (1000, 500, 150), "test": (300, 300, 100)}
CATEGORIES = ("positive", "adversarial", "speech")  # the tool's names, in that order
CREDIT = {"train": 1650, "test": 700}  # clips that the free credit pays for

PODCASTS = "emilia_en"
# Hours of each source, for both halves together. Podcasts first: they can refuse access.
MEDIA = {
    PODCASTS: 10,
    "audioset_eval": 20,
    "fma": 8,
    "voxpopuli_en_accented": 8,
    "voxpopuli_de": 2,
    "voxpopuli_fr": 2,
}
MEDIA_CLIP = 60 * clips.RATE  # samples in each file of the pool

STEPS = 5000
# The synthetic voices speak at nearly one speed, and people do not. So the training also
# gets a faster and a slower copy of each wake word and similar phrase.
LENGTHS = ((0.5, 1.0), (1.0, 2.5))  # times the length of the clip
LONGEST = 1.9  # seconds of a phrase that fit in the window of the training
FRAME = 1280  # samples for each score of the model
# Samples before a score that it can depend on. Each of the 4 blocks of the model looks
# 32 scores back and then 14 more, and its last part 15: 199 in all, and a little for the
# first layers.
CONTEXT = 200 * FRAME
SPREAD = 2.0  # the exported score is sigmoid((raw score - limit) / SPREAD)


def speech_config() -> Any:
    from livekit.wakeword_train.config import BENCH_CACHE
    from livekit_wakeword_bench.config import SplitSpec, make_config

    knobs = {
        f"pronunciations.{WAKE_WORD}": PRONUNCIATION,
        "hard_negatives": SIMILAR,
        "cache_dir": str(BENCH_CACHE),
    }
    config = make_config(WAKE_WORD, knobs=knobs)
    config.splits = {
        split: SplitSpec(
            n_positive=wake,
            n_adversarial=similar,
            n_speech=sentences,
            augment=split == "test",  # the training adds its own noise
        )
        for split, (wake, similar, sentences) in CLIPS.items()
    }
    return config


def need_key() -> None:
    names = ("LIVEKIT_URL", "LIVEKIT_API_KEY", "LIVEKIT_API_SECRET")
    if missing := [name for name in names if not os.environ.get(name)]:
        sys.exit(f"Set {', '.join(missing)} in the environment.")


def samples(data: Path) -> None:
    from livekit_wakeword_bench.preview import preview_config

    need_key()
    made = preview_config(speech_config(), data / "samples", n=8)
    for clip in made:
        print(clip.path or f"failed: {clip.model} {clip.voice}")
    if any(clip.path is None for clip in made):
        sys.exit("Start samples again. It asks only for the failed ones.")
    print("If the word sounds right, continue with: voices --samples-ok")


def check_voices(folder: Path, splits: Iterable[str] = CLIPS) -> None:
    """Stop unless each of the splits holds exactly the planned clips."""
    import pyarrow.parquet

    for split in splits:
        found = Counter()
        for path in sorted((folder / "data").glob(f"{split}-*.parquet")):
            table = pyarrow.parquet.read_table(path, columns=["category"])
            found.update(table["category"].to_pylist())
        planned = Counter(dict(zip(CATEGORIES, CLIPS[split], strict=True)))
        if found != planned:
            sys.exit(
                f"The voices in {folder} are not complete: the {split} set has "
                f"{dict(found)}, planned {dict(planned)}. "
                "Delete the folder and run the step voices again."
            )


def voices(data: Path, samples_ok: bool) -> None:
    if not samples_ok:
        sys.exit("Listen to the samples first. If they sound right, add --samples-ok.")
    if (data / "voices").exists():
        check_voices(data / "voices")
        print(f"The voices are complete, in {data / 'voices'}")
        return
    need_key()
    from livekit_wakeword_bench.generate import Generator

    part = data / "voices.part"
    shutil.rmtree(part, ignore_errors=True)
    config = speech_config()
    generator = Generator(config, part)
    plans = {s: generator.plan(s, spec) for s, spec in config.splits.items()}
    planned = {split: len(plan) for split, plan in plans.items()}
    if planned != CREDIT:
        sys.exit(f"Nothing requested: {planned} clips planned, {CREDIT} allowed.")

    # The tool itself would request, and pay for, equal pieces of speech more than once.
    pieces = {
        request.key(): request
        for plan in plans.values()
        for clip in plan
        for request in generator._requests(clip)
    }

    async def request_all() -> list[bool]:
        async with generator._synth() as service:
            return await asyncio.gather(*map(service.ensure, pieces.values()))

    print(
        f"{sum(planned.values())} clips from {len(pieces)} pieces of speech", flush=True
    )
    if missing := asyncio.run(request_all()).count(False):
        sys.exit(
            f"The voices are incomplete: {missing} pieces are missing. "
            "Start voices again. It asks only for the missing ones."
        )
    generator.run()
    check_voices(part)
    part.rename(data / "voices")
    print(f"The voices are complete, in {data / 'voices'}")


def write_halves(
    items: Iterable[tuple[np.ndarray, str, str]], count: int, folder: Path
) -> None:
    """Cut `items` into `count` files of 60 seconds for each half.

    Each item goes into one half only, and a repeated item is left out.
    """
    import soundfile

    items = iter(items)
    seen = set()
    for half in ("first", "second"):
        (folder / half).mkdir(parents=True)
        number = 0
        sound = np.zeros(0, np.float32)
        for audio, _, _ in items:
            digest = hashlib.sha256(audio.tobytes()).digest()
            if digest in seen:
                continue
            seen.add(digest)
            sound = np.concatenate([sound, audio])
            while len(sound) >= MEDIA_CLIP and number < count:
                path = folder / half / f"{number:04d}.flac"
                soundfile.write(path, sound[:MEDIA_CLIP], clips.RATE, "PCM_16")
                sound = sound[MEDIA_CLIP:]
                number += 1
            if number == count:
                break
        else:
            sys.exit(f"{folder.stem} has too little sound for {2 * count} minutes.")


def mix(podcasts: bool) -> dict[str, int]:
    """The hours of each source. Without podcasts, TV and video fill their hours."""
    hours = dict(MEDIA)
    if not podcasts:
        hours["audioset_eval"] += hours.pop(PODCASTS)
    return hours


def complete(folder: Path, hours: dict[str, int]) -> bool:
    """Whether both halves of each source in `folder` have their hours."""
    return all(
        len(list((folder / source / half).glob("*.flac"))) == round(wanted * 30)
        for source, wanted in hours.items()
        for half in ("first", "second")
    )


def check_media(data: Path) -> None:
    if not any(complete(data / "media", mix(podcasts)) for podcasts in (True, False)):
        sys.exit(
            f"The media in {data / 'media'} is not complete. "
            "Delete the folder and run the step media again."
        )


def media(data: Path, podcasts: bool) -> None:
    from huggingface_hub.errors import GatedRepoError
    from livekit_wakeword_bench import media as tool

    if (data / "media").exists():
        check_media(data)
    else:
        hours = mix(podcasts)
        pool = data / "media.part"
        for source in {path.name for path in pool.glob("*")} - set(hours):
            shutil.rmtree(pool / source)
        for source, wanted in hours.items():
            if (pool / source).exists():
                # An earlier start may have wanted other hours of this source.
                if complete(pool, {source: wanted}):
                    continue
                shutil.rmtree(pool / source)
            part = pool / f"{source}.part"
            try:
                write_halves(tool._stream(source), wanted * 30, part)
            except GatedRepoError:
                shutil.rmtree(part)
                sys.exit(
                    "Hugging Face refuses access to the podcasts. Accept the terms at "
                    "https://huggingface.co/datasets/amphion/Emilia-Dataset and log in "
                    "with: hf auth login. Or add --without-podcasts."
                )
            part.rename(pool / source)
        pool.rename(data / "media")
    for half in ("first", "second"):
        print(f"{half} half: {describe_media(data, half)}")


def media_files(data: Path, half: str) -> list[Path]:
    return sorted((data / "media").glob(f"*/{half}/*.flac"))


def media_hours(data: Path, half: str) -> float:
    return len(media_files(data, half)) * MEDIA_CLIP / clips.RATE / 3600


def describe_media(data: Path, half: str) -> str:
    """For example "25.0 hours (podcasts 5.0, TV and video 10.0, ...)"."""
    names = {PODCASTS: "podcasts", "audioset_eval": "TV and video", "fma": "music"}
    files = Counter(
        names.get(path.parts[-3], "speeches") for path in media_files(data, half)
    )
    total = files.total()
    parts = [
        f"{name} {media_hours(data, half) * n / total:.1f}" for name, n in files.items()
    ]
    if "podcasts" not in files:
        parts.append("no podcasts")
    return f"{media_hours(data, half):.1f} hours ({', '.join(parts)})"


def own_clips(data: Path, sessions: list[str]) -> Path:
    """Write the clips of the sessions in the format of the training tool."""
    from livekit_wakeword_bench.dataset import ShardWriter

    folder = data / "cache" / "own"
    shutil.rmtree(folder, ignore_errors=True)
    writer = ShardWriter(folder, "train", clips.RATE)
    for name in sessions:
        session = clips.session_dir(data, name)
        for line in clips.read_session(session):
            # The loader skips all other categories. It reads the times of a wake word
            # from the phrase columns and those of other speech from the other two.
            wake = {"wake": True, "other": False}[line["kind"]]
            times = {"onset_s": line["start"], "offset_s": line["end"]}
            if wake:
                times |= {f"phrase_{key}": value for key, value in times.items()}
            meta = {
                "id": f"{name}/{line['file']}",
                "category": "positive" if wake else "adversarial",
                "label": int(wake),
                "wake_word": WAKE_WORD,
                "text": line["text"],
                **times,
            }
            writer.add(clips.read_wav(session / line["file"]) / 32768, meta)
    writer.flush()
    return folder


def stretched(sound: np.ndarray, factor: float, folder: Path) -> np.ndarray:
    """The sound at another length and the same pitch, from the program rubberband."""
    import soundfile

    before, after = folder / "before.wav", folder / "after.wav"
    soundfile.write(before, sound, clips.RATE, "PCM_16")
    command = ["rubberband", "--quiet", "--fine", "--time", f"{factor:.4f}"]
    subprocess.run([*command, before, after], check=True, capture_output=True)
    return soundfile.read(after, dtype="float32")[0]


def _other_lengths(item: tuple[np.ndarray, dict[str, Any], int]) -> list[Any]:
    sound, meta, seed = item
    start, end = meta["phrase_onset_s"], meta["phrase_offset_s"]
    random = np.random.default_rng(seed)
    made = []
    with tempfile.TemporaryDirectory() as folder:
        for number, (low, high) in enumerate(LENGTHS):
            factor = float(np.exp(random.uniform(np.log(low), np.log(high))))
            factor = min(factor, max(1.0, LONGEST / (end - start)))
            # The training puts the end of the phrase into its window. It reads the times
            # of a similar phrase from the columns without "phrase".
            times = {"onset_s": start * factor, "offset_s": end * factor}
            times |= {f"phrase_{key}": value for key, value in times.items()}
            made.append(
                (
                    stretched(sound, factor, Path(folder)),
                    meta | times | {"id": f"{meta['id']}/length-{number}"},
                )
            )
    return made


def other_lengths(data: Path) -> Path:
    """Write copies of the training voices with other lengths."""
    from livekit_wakeword_bench import WakeWordData
    from livekit_wakeword_bench.dataset import ShardWriter

    folder = data / "cache" / "lengths"
    shutil.rmtree(folder, ignore_errors=True)
    writer = ShardWriter(folder, "train", clips.RATE)
    voices = WakeWordData(str(data / "voices"), split="train")
    items = [
        (clip.audio, clip.meta, seed)
        for seed, clip in enumerate(voices)
        if clip.meta["category"] != "speech"
    ]
    with ThreadPoolExecutor(os.cpu_count()) as pool:  # rubberband does the work
        for copies in pool.map(_other_lengths, items):
            for sound, meta in copies:
                writer.add(sound, meta)
    writer.flush()
    return folder


def keep_private(data: Path) -> None:
    """Make the training tool and its loader keep their copies of clips in `data`."""
    import datasets.config
    from livekit.wakeword_train import data as tool

    tool.CACHE = data / "cache"
    tool.CACHE.mkdir(parents=True, exist_ok=True)
    # As for the clips: another data folder can be inside a repository.
    (tool.CACHE / ".gitignore").write_text("*\n", encoding="utf-8")
    datasets.config.HF_DATASETS_CACHE = data / "cache" / "datasets"


def wakes(scores: np.ndarray, limit: float) -> int:
    """The wakes in the scores of one sound."""
    at = np.flatnonzero(scores >= limit)
    return int(len(at) > 0) + int(np.count_nonzero(clips.new_wake(np.diff(at))))


def by_source(files: list[Path], scores: list[np.ndarray]) -> list[np.ndarray]:
    """Join the scores of the media files that were cut from one stream of sound."""
    streams = defaultdict(list)
    for path, score in zip(files, scores, strict=True):
        streams[path.parent].append(score)  # <source>/<half>, in the order of `files`
    return [np.concatenate(parts) for parts in streams.values()]


def choose_limit(scores: list[np.ndarray], hours: float) -> float:
    """The lowest limit with at most 1 wake in 24 hours. No sound here has the word."""
    allowed = int(hours / 24)
    highest = np.array([s.max() for s in scores])
    for value in np.unique(np.concatenate(scores))[::-1]:
        loud = np.flatnonzero(highest >= value)
        if sum(wakes(scores[i], value) for i in loud) > allowed:
            return float(value) + 0.01
    raise ValueError(
        "No limit gives more than 1 wake in 24 hours. The sound is too short."
    )


_model: Any = None  # the model of a scoring process


def _load(path: Path) -> None:
    global _model
    import onnxruntime
    from livekit.wakeword import WakeWordModel

    options: Any = onnxruntime.SessionOptions()  # pyright: ignore[reportAttributeAccessIssue]
    options.intra_op_num_threads = 1
    _model = WakeWordModel(models=[path], sess_options=options)


Media = tuple[Path | None, Path]  # the file before, from the same stream, and the file


def with_before(files: list[Path]) -> list[Media]:
    before = [None, *files]
    return [
        (last if last and last.parent == path.parent else None, path)
        for last, path in zip(before, files, strict=False)
    ]


def media_sound(before: Path | None, path: Path) -> tuple[clips.Samples, int]:
    """The sound of a media file after the end of the one before it, so that the model
    hears it as in one stream. Also the number of scores of that context.
    """
    sound = read_media(path)
    if before is None:
        return sound, 0
    context = read_media(before)[-CONTEXT:]
    return np.concatenate([context, sound]), len(context) // FRAME


def _score(sound: Media | clips.Samples) -> np.ndarray:
    samples, skip = (
        (sound, 0) if isinstance(sound, np.ndarray) else media_sound(sound[0], sound[1])
    )
    _model.reset()
    starts = range(0, len(samples) - FRAME + 1, FRAME)
    steps = [_model.predict(samples[i : i + FRAME]) for i in starts]
    return np.array([score for step in steps for score in step.values()])[skip:]


def score(model: Path, sounds: Sequence[Media | clips.Samples]) -> list[np.ndarray]:
    """The scores of the model file, one for each 80 ms, for each sound on its own.
    A media file also gets its context, which has no scores in the result.
    """
    workers = max(1, (os.cpu_count() or 1) // 2)
    context = multiprocessing.get_context("spawn")
    with ProcessPoolExecutor(workers, context, _load, (model,)) as pool:
        return list(pool.map(_score, sounds, chunksize=4))


def read_media(path: Path) -> clips.Samples:
    import soundfile

    return soundfile.read(path, dtype="int16")[0]


def raw_scores(detector: Any, sound: clips.Samples) -> np.ndarray:
    """The scores before the export, for the same moments as in `score`."""
    import torch

    # The exported model starts after 2 seconds of silence. The first score needs 16 frames.
    silence = 2 * clips.RATE
    padded = np.concatenate([np.zeros(silence, np.int16), sound])
    device = next(detector.parameters()).device
    with torch.no_grad():
        out = detector(torch.from_numpy(padded / np.float32(32768))[None].to(device))
    return out[0].float().cpu().numpy()[silence // FRAME - 15 :]


def raw_media_scores(detector: Any, files: list[Path]) -> list[np.ndarray]:
    sounds = (media_sound(*item) for item in with_before(files))
    return [raw_scores(detector, sound)[skip:] for sound, skip in sounds]


def fit(data: Path, out: Path, sessions: list[str], device: str) -> None:
    if out.exists():
        sys.exit(f"{out} exists. Choose another file.")
    if len(set(sessions)) < len(sessions):
        sys.exit("--session names a session more than once.")
    for name in sessions:
        roles = {
            line["role"] for line in clips.read_session(clips.session_dir(data, name))
        }
        if roles != {"train"}:
            sys.exit(
                f"Session {name} is not for training. Its roles: {roles or 'none'}"
            )
    for step in ("voices", "media"):
        if not (data / step).exists():
            sys.exit(f"Run the step {step} first.")
    check_voices(data / "voices")
    check_media(data)

    from livekit.wakeword_train import loop
    from livekit.wakeword_train.encoders import load_pretrained
    from livekit.wakeword_train.export import calibrate, export_streaming
    from livekit.wakeword_train.pipeline import STANDARD_P_PARTY

    keep_private(data)
    speech = [str(data / "voices"), str(other_lengths(data))]
    if sessions:
        speech += [str(own_clips(data, sessions))] * 2  # each clip counts twice
    start = load_pretrained("standard").bake(WAKE_WORD)
    augment = replace(loop.default_aug(start), p_party=STANDARD_P_PARTY)
    config = loop.TrainConfig(steps=STEPS, aug=augment)
    detector = loop.train(start, speech, config, device=device)

    files = media_files(data, "first")
    before = raw_media_scores(detector, files)
    limit = choose_limit(by_source(files, before), media_hours(data, "first"))
    out.parent.mkdir(parents=True, exist_ok=True)
    part = out.with_name(out.name + ".part")
    export_streaming(
        calibrate(copy.deepcopy(detector).cpu(), limit, SPREAD),
        part,
        metadata={
            "wake_word": WAKE_WORD,
            "language": "en",
            "threshold": "0.5",
            "format": "livekit-wakeword-v2",
        },
    )
    after = score(part, with_before(files))
    apart = max(
        np.abs(new - 1 / (1 + np.exp((limit - old) / SPREAD))).max()
        for old, new in zip(before, after, strict=True)
    )
    if apart > 0.01:
        part.unlink()
        sys.exit(f"The exported scores differ by {apart:.3f}. No model was written.")
    os.link(part, out)  # unlike a rename, this never replaces a file
    part.unlink()
    print(f"The model is in {out}")
    print(f"Raw limit {limit:.2f}, which is score 0.5 in the file.")
    print(
        f"With it, {sum(wakes(s, 0.5) for s in by_source(files, after))} false wakes "
        "in the first half: "
        f"{describe_media(data, 'first')}"
    )


def main() -> None:
    logging.basicConfig(level=logging.WARNING)
    logging.getLogger("livekit.wakeword_train").setLevel(logging.INFO)
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument(
        "--data", type=Path, default=clips.DATA, help="default: %(default)s"
    )
    steps = parser.add_subparsers(dest="step", required=True)
    steps.add_parser("samples", parents=[common])
    step = steps.add_parser("voices", parents=[common])
    step.add_argument(
        "--samples-ok", action="store_true", help="the samples sound right"
    )
    step = steps.add_parser("media", parents=[common])
    step.add_argument("--without-podcasts", action="store_true")
    step = steps.add_parser("fit", parents=[common])
    step.add_argument("--out", type=Path, required=True, help="the new model file")
    step.add_argument(
        "--session", nargs="+", action="extend", default=[], help="recorded sessions"
    )
    args = parser.parse_args()

    if args.step == "samples":
        samples(args.data)
    elif args.step == "voices":
        voices(args.data, args.samples_ok)
    elif args.step == "media":
        media(args.data, not args.without_podcasts)
    else:
        fit(args.data, args.out, args.session, "cuda")


if __name__ == "__main__":
    main()
