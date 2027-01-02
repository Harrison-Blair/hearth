"""The clip format shared by the recorder and the trainer.

A session is the folder <data>/clips/<session>/. It holds <microphone>/<number>.wav
files (16 kHz mono 16-bit; a retake is <number>-2.wav) and clips.jsonl with one JSON line for each file: file
(relative to the session folder), microphone, role ("train" or "test"), kind ("wake"
or "other"), text, place, and start and end of the phrase in seconds from the start
of the file.
"""

import json
import os
import sys
import wave
from pathlib import Path

import numpy as np
import numpy.typing as npt

RATE = 16_000
"""Samples per second."""

DATA = Path(__file__).resolve().parents[2] / "data" / "wake-word"
"""The default data folder, in the root of the repository that holds this file."""

Samples = npt.NDArray[np.int16]

WAKE_GAP = 4  # scores of 80 ms: 0.32 seconds


def new_wake(gap):
    """The one rule for counting wakes. `gap` is the number of scores, one or an array,
    from the last score at the wake limit to this one. A wake ends when the score stayed
    below the limit for 0.32 seconds.
    """
    return gap > WAKE_GAP


def session_dir(data: Path, name: str) -> Path:
    """The folder of the session `name` in the data folder `data`."""
    if name != Path(name).name or name in ("", ".."):
        sys.exit(f'"{name}" is not a session name. Give one plain folder name.')
    return data / "clips" / name


def read_session(session: Path) -> list[dict]:
    """The lines of clips.jsonl, start and end in seconds. Empty for a new session."""
    path = session / "clips.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def read_wav(path: Path) -> Samples:
    """The samples of a 16 kHz mono 16-bit WAV file."""
    with wave.open(str(path), "rb") as wav:
        form = (wav.getframerate(), wav.getnchannels(), wav.getsampwidth())
        if form != (RATE, 1, 2):
            raise ValueError(f"{path} is not a 16 kHz mono 16-bit WAV file")
        return np.frombuffer(wav.readframes(wav.getnframes()), dtype=np.int16)


def clip_number(file: str) -> int:
    """The prompt number in the "file" of a clip line: 0002.wav or 0002-2.wav."""
    return int(Path(file).stem.split("-")[0])


def write_clips(session: Path, number: int, clips: list[tuple[dict, Samples]]) -> None:
    """Store the clips of prompt `number` and replace all earlier ones of that number.

    Each clip is (line, samples): the line without "file", with start and end in
    seconds, and 16 kHz mono samples. No clips change nothing. The new clips get
    other file names than the earlier ones, so those stay until clips.jsonl, which
    is replaced in one step, names the new ones.
    """
    if not clips:
        return
    lines = read_session(session)
    old = {line["file"] for line in lines if clip_number(line["file"]) == number}
    lines = [line for line in lines if line["file"] not in old]
    name, take = f"{number:04d}.wav", 1
    while any(Path(file).name == name for file in old):
        take += 1
        name = f"{number:04d}-{take}.wav"
    session.mkdir(parents=True, exist_ok=True)
    # Another data folder can be inside a repository. Keep the recordings out of Git.
    (session / ".gitignore").write_text("*\n", encoding="utf-8")
    for line, samples in clips:
        file = f"{line['microphone']}/{name}"
        (session / file).parent.mkdir(parents=True, exist_ok=True)
        with wave.open(str(session / file), "wb") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(RATE)
            wav.writeframes(samples.tobytes())
        lines.append({"file": file, **line})
    part = session / "clips.jsonl.part"
    part.write_text(
        "".join(json.dumps(line) + "\n" for line in lines), encoding="utf-8"
    )
    os.replace(part, session / "clips.jsonl")
    for file in old:
        (session / file).unlink()


def find_phrase(samples: Samples, pause: float = 0.4) -> tuple[float, float] | None:
    """Start and end of the loudest phrase of find_phrases. None if there is none."""

    def energy(phrase: tuple[float, float]) -> float:
        first, last = (round(t * RATE) for t in phrase)
        return float(np.sum(samples[first:last].astype(float) ** 2))

    return max(find_phrases(samples, pause), key=energy, default=None)


def find_phrases(samples: Samples, pause: float = 0.4) -> list[tuple[float, float]]:
    """Start and end, in seconds, of each spoken phrase in a 16 kHz mono clip. A silence
    of `pause` seconds or more ends a phrase.

    The clip must hold some room noise besides the speech, because the noise level
    comes from the quietest tenth of the clip.
    """
    size, step = RATE // 50, RATE // 100  # 20 ms frames, one each 10 ms
    if len(samples) < size:
        return []
    frames = np.lib.stride_tricks.sliding_window_view(samples / 32768, size)[::step]
    spectrum = np.fft.rfft(frames * np.hanning(size))
    # Only the band of speech, so that hum and rumble of the room do not count.
    band = np.fft.rfftfreq(size, 1 / RATE)
    spectrum = spectrum[:, (band >= 150) & (band <= 5000)]
    # Mean power of the band. The constant is about -90 dB and avoids log(0).
    power = (np.abs(spectrum) ** 2).sum(axis=1) / size + 1e-9
    level = 10 * np.log10(power)
    # 8 dB above the room noise, and never below the noise of a dead input.
    loud = level > max(np.percentile(level, 10) + 8, -65)

    edges = np.flatnonzero(np.diff(np.concatenate(([0], loud.astype(np.int8), [0]))))
    parts: list[list[int]] = []
    for first, after in zip(edges[::2], edges[1::2], strict=True):
        if after - first < 6:  # a click, such as a key: under 60 ms
            continue
        if parts and first - parts[-1][1] < round(pause * RATE / step):
            parts[-1][1] = after
        else:
            parts.append([first, after])
    return [
        (float(first * step / RATE), float(((after - 1) * step + size) / RATE))
        for first, after in parts
        if after - first >= 20  # at least 0.2 s
    ]
