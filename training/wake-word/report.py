"""Print the report of one model: recorded clips, synthetic clips and media."""

import argparse
import hashlib
import io
import math
import sys
from collections import Counter
from pathlib import Path

import numpy as np

import clips
import train

LIMIT = 0.5  # train.py moves the wake limit of each model to this score
LATE = 1.0  # seconds after the end of the word in which a wake still counts


def padded(samples: clips.Samples, end: float) -> clips.Samples:
    """The clip with silence after it, so that the model hears all of LATE."""
    length = math.ceil((end + LATE) * clips.RATE)
    return np.pad(samples, (0, max(0, length - len(samples))))


def heard(scores: np.ndarray, start: float, end: float) -> bool:
    """Whether the model wakes from the start of the word until LATE after its end."""
    times = np.arange(1, len(scores) + 1) * train.FRAME / clips.RATE
    during = (times >= start) & (times <= end + LATE)
    return bool((scores[during] >= LIMIT).any())


def recorded_clips(data: Path) -> tuple[list[dict], list[clips.Samples]]:
    """The lines, each with its session, and the sounds of all test sessions."""
    lines, sounds = [], []
    for path in sorted((data / "clips").glob("*/clips.jsonl")):
        for line in clips.read_session(path.parent):
            if line["role"] == "test":
                lines.append(line | {"session": path.parent.name})
                sound = clips.read_wav(path.parent / line["file"])
                sounds.append(padded(sound, line["end"]))
    return lines, sounds


def recorded_report(
    lines: list[dict], scores: dict[str, list[np.ndarray]]
) -> list[str]:
    """One line for each session, place and microphone, with each model's numbers."""
    if not lines:
        return ["There is no recorded test session yet."]
    total = Counter()
    good = {model: Counter() for model in scores}
    for i, line in enumerate(lines):
        wake = line["kind"] == "wake"
        row = (line["session"], not wake, line["place"], line["microphone"])
        total[row] += 1
        for model, all_scores in scores.items():
            if wake:
                good[model][row] += heard(all_scores[i], line["start"], line["end"])
            else:
                good[model][row] += train.wakes(all_scores[i], LIMIT) > 0
    text = []
    for row in sorted(total):
        session, other, place, microphone = row
        what = "false wakes on other phrases" if other else "heard"
        numbers = ", ".join(
            f"{model} {good[model][row]} of {total[row]}" for model in scores
        )
        text.append(f"{session}, {place}, {microphone}, {what}: {numbers}")
    return text


def synthetic_report(data: Path, model: Path) -> list[str]:
    import pyarrow.parquet
    import soundfile

    rows, sounds = [], []
    for path in sorted((data / "voices" / "data").glob("test-*.parquet")):
        for row in pyarrow.parquet.read_table(path).to_pylist():
            sound = soundfile.read(io.BytesIO(row["audio"]["bytes"]), dtype="int16")[0]
            if row["label"]:
                sound = padded(sound, row["phrase_offset_s"])
            rows.append(row)
            sounds.append(sound)
    good, total = Counter(), Counter()
    for row, scores in zip(rows, train.score(model, sounds), strict=True):
        total[row["label"]] += 1
        if row["label"]:
            good[1] += heard(scores, row["phrase_onset_s"], row["phrase_offset_s"])
        else:
            good[0] += train.wakes(scores, LIMIT) > 0
    return [
        f"heard: {good[1]} of {total[1]}",
        f"false wakes on other phrases: {good[0]} of {total[0]}",
    ]


def media_report(data: Path, model: Path) -> list[str]:
    files = train.media_files(data, "second")
    streams = train.by_source(files, train.score(model, train.with_before(files)))
    count = sum(train.wakes(s, LIMIT) for s in streams)
    hours = train.media_hours(data, "second")
    result = f"{count} false wakes in {hours:.1f} hours"
    if count == 0:
        # No event in this time: a Poisson rate above -ln(0.05) has a chance below 5%.
        most = -math.log(0.05) * 24 / hours
        result += f" (95% upper limit: {most:.1f} in 24 hours)"
    return [
        result,
        f"this second half: {train.describe_media(data, 'second')}",
        f"first half, which set the wake limit: {train.describe_media(data, 'first')}",
    ]


def model_id(path: Path) -> str:
    """A short name for the content of a model file."""
    return hashlib.sha256(path.read_bytes()).hexdigest()[:12]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", type=Path)
    parser.add_argument("--compare", type=Path, help="a model without recorded clips")
    parser.add_argument(
        "--data", type=Path, default=clips.DATA, help="default: %(default)s"
    )
    args = parser.parse_args()
    for step in ("voices", "media"):
        if not (args.data / step).exists():
            sys.exit(f"Run the step {step} of train.py first.")
    train.check_voices(args.data / "voices", ["test"])
    train.check_media(args.data)

    models = [args.model] + ([args.compare] if args.compare else [])
    print(f"Report of {args.model.name} ({model_id(args.model)})")
    lines, sounds = recorded_clips(args.data)
    scores = {str(path): train.score(path, sounds) for path in models if lines}
    parts = {
        "Your clips from another day, never used in training": recorded_report(
            lines, scores
        ),
        "Synthetic voices, never used in training": synthetic_report(
            args.data, args.model
        ),
        "TV, music, speeches and podcasts": media_report(args.data, args.model),
    }
    for title, text in parts.items():
        print(f"\n{title}")
        for line in text:
            print(f"  {line}")


if __name__ == "__main__":
    main()
