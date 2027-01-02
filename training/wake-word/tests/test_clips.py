import errno
import subprocess
import sys
import wave
from pathlib import Path

import numpy as np
import pytest

import clips


def noise(seconds: float, level: float = 100, seed: int = 1) -> np.ndarray:
    random = np.random.default_rng(seed)
    return random.normal(0, level, round(seconds * clips.RATE))


def voice(seconds: float, level: float) -> np.ndarray:
    """A voiced sound: a 140 Hz tone with harmonics, `level` is its RMS."""
    t = np.arange(round(seconds * clips.RATE)) / clips.RATE
    wave = sum(np.sin(2 * np.pi * 140 * n * t) / n for n in range(1, 12))
    return wave / np.std(wave) * level


def put(sound: np.ndarray, part: np.ndarray, at: float) -> None:
    first = round(at * clips.RATE)
    sound[first : first + len(part)] += part


@pytest.mark.parametrize("level", [250, 8000], ids=["quiet", "loud"])
def test_finds_a_phrase_in_room_noise(level: float) -> None:
    sound = noise(3)
    put(sound, voice(0.65, level), 0.8)
    found = clips.find_phrase(sound.astype(np.int16))
    assert found
    assert found == pytest.approx((0.8, 1.45), abs=0.1)


def test_keeps_a_phrase_with_a_pause_whole_and_ignores_key_clicks() -> None:
    sound = noise(5)
    put(sound, noise(0.03, 6000, seed=2), 0.75)
    put(sound, voice(0.5, 1000), 1.0)
    put(sound, voice(0.6, 1000), 1.75)
    put(sound, noise(0.03, 6000, seed=3), 2.6)
    found = clips.find_phrase(sound.astype(np.int16))
    assert found
    assert found == pytest.approx((1.0, 2.35), abs=0.1)


@pytest.mark.parametrize(
    "sound",
    [noise(3), noise(3, 2000), np.zeros(3 * clips.RATE), noise(3, 1), noise(0.001)],
    ids=["room", "loud room", "dead input", "almost dead input", "too short"],
)
def test_finds_no_phrase_without_one(sound: np.ndarray) -> None:
    assert clips.find_phrase(sound.astype(np.int16)) is None


def line(microphone: str, text: str) -> dict:
    return {
        "microphone": microphone,
        "role": "train",
        "kind": "wake",
        "text": text,
        "place": "desk",
        "start": 0.5,
        "end": 1.0,
    }


def samples(value: int) -> np.ndarray:
    return np.full(clips.RATE, value, dtype=np.int16)


def test_a_retake_replaces_every_clip_of_its_number(tmp_path: Path) -> None:
    clips.write_clips(tmp_path, 1, [(line("a", "one"), samples(1))])
    clips.write_clips(
        tmp_path, 2, [(line("a", "old"), samples(2)), (line("b", "old"), samples(3))]
    )
    clips.write_clips(tmp_path, 2, [(line("a", "new"), samples(4))])

    stored = clips.read_session(tmp_path)
    assert [(s["file"], s["text"]) for s in stored] == [
        ("a/0001.wav", "one"),
        ("a/0002-2.wav", "new"),
    ]
    assert clips.read_wav(tmp_path / "a/0001.wav")[0] == 1
    assert clips.read_wav(tmp_path / "a/0002-2.wav")[0] == 4
    assert not (tmp_path / "a/0002.wav").exists()
    assert not (tmp_path / "b/0002.wav").exists()


def test_git_ignores_clips_in_any_folder(tmp_path: Path) -> None:
    subprocess.run(["git", "init", "--quiet", tmp_path], check=True)
    clips.write_clips(tmp_path / "day1", 1, [(line("a", "one"), samples(1))])
    command = ["git", "-C", tmp_path, "status", "--porcelain", "--untracked-files=all"]
    assert subprocess.run(command, check=True, capture_output=True).stdout == b""


@pytest.mark.parametrize("stop_at", range(1, 3))
def test_a_stop_at_any_moment_keeps_the_finished_clips(
    tmp_path: Path, stop_at: int
) -> None:
    clips.write_clips(tmp_path, 1, [(line("a", "one"), samples(1))])
    clips.write_clips(tmp_path, 2, [(line("a", "old"), samples(2))])
    # Kill a real process just before its n-th rename or removal of a file.
    script = f"""
import os, sys
from pathlib import Path
sys.path.insert(0, {str(Path(clips.__file__).parent)!r})
import numpy as np, clips
calls = 0
def stopping(real):
    def call(*args, **kwargs):
        global calls
        calls += 1
        if calls == {stop_at}:
            os._exit(9)
        return real(*args, **kwargs)
    return call
os.replace = stopping(os.replace)
Path.unlink = stopping(Path.unlink)
new = [(dict({line("a", "new")!r}, microphone=m), np.full(16000, 3, np.int16)) for m in "ab"]
clips.write_clips(Path({str(tmp_path)!r}), 2, new)
"""
    assert subprocess.run([sys.executable, "-c", script], check=False).returncode == 9

    stored = clips.read_session(tmp_path)
    assert stored[0]["text"] == "one"
    for entry in stored:
        value = {"one": 1, "old": 2, "new": 3}[entry["text"]]
        assert np.array_equal(clips.read_wav(tmp_path / entry["file"]), samples(value))


@pytest.mark.parametrize(
    "name", ["", ".", "..", "a/b", "../day1", "/tmp/day1", "day1/"]
)
def test_a_session_name_is_one_plain_folder_name(tmp_path: Path, name: str) -> None:
    with pytest.raises(SystemExit, match="not a session name"):
        clips.session_dir(tmp_path, name)


def two_clips(folder: Path) -> list[dict]:
    clips.write_clips(folder, 2, [(line("a", "old"), samples(2))] * 1)
    clips.write_clips(folder, 2, [(line(m, "old"), samples(2)) for m in "ab"])
    return clips.read_session(folder)


def test_an_empty_take_keeps_the_earlier_one(tmp_path: Path) -> None:
    old = two_clips(tmp_path)
    clips.write_clips(tmp_path, 2, [])
    assert clips.read_session(tmp_path) == old
    assert all(clips.read_wav(tmp_path / e["file"])[0] == 2 for e in old)


@pytest.mark.parametrize(("fails", "at"), [("wave", 1), ("wave", 2), ("text", 1)])
def test_a_full_disk_keeps_the_earlier_take(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, fails: str, at: int
) -> None:
    old = two_clips(tmp_path)
    owner, name = (
        (wave.Wave_write, "writeframes") if fails == "wave" else (Path, "write_text")
    )
    real, calls = getattr(owner, name), []

    def full(*args, **kwargs):
        calls.append(1)
        if len(calls) == at:
            raise OSError(errno.ENOSPC, "No space left on device")
        return real(*args, **kwargs)

    monkeypatch.setattr(owner, name, full)
    with pytest.raises(OSError, match="No space"):
        clips.write_clips(tmp_path, 2, [(line(m, "new"), samples(3)) for m in "ab"])
    assert clips.read_session(tmp_path) == old
    assert all(clips.read_wav(tmp_path / e["file"])[0] == 2 for e in old)
