"""report.py with scores and sounds whose results are counted by hand."""

import os
import subprocess
import sys
from pathlib import Path

import numpy as np
import pytest

import clips
import report
import train

FOLDER = Path(report.__file__).parent


def line(kind: str, place: str, microphone: str) -> dict:
    return {
        "kind": kind,
        "place": place,
        "microphone": microphone,
        "start": 0.8,
        "end": 1.6,
        "session": "s",
    }


def scores(*high: int) -> np.ndarray:
    """40 scores, each for 0.08 s. Only the scores with these numbers are 0.5."""
    values = np.full(40, 0.49)
    values[list(high)] = 0.5
    return values


def test_recorded_clips_for_each_place_microphone_and_model() -> None:
    lines = [
        line("wake", "at the desk", "desk"),
        line("wake", "at the desk", "desk"),
        line("wake", "at the desk", "webcam"),
        line("wake", "across the room", "desk"),
        line("other", "at the desk", "desk"),
        line("other", "at the desk", "desk"),
    ]
    text = report.recorded_report(
        lines,
        {
            "with": [scores(15), scores(20), scores(15), scores(), scores(5), scores()],
            "without": [scores(), scores(15), scores(), scores(), scores(1), scores(2)],
        },
    )
    assert text == [
        "s, across the room, desk, heard: with 0 of 1, without 0 of 1",
        "s, at the desk, desk, heard: with 2 of 2, without 1 of 2",
        "s, at the desk, webcam, heard: with 1 of 1, without 0 of 1",
        "s, at the desk, desk, false wakes on other phrases: with 1 of 2, without 2 of 2",
    ]
    assert report.recorded_report([], {}) == ["There is no recorded test session yet."]


def test_each_test_session_is_reported_on_its_own(tmp_path) -> None:
    for name, role in (("old", "test"), ("new", "test"), ("own", "train")):
        row = line("wake", "at the desk", "desk") | {"role": role, "text": "x"}
        sound = np.zeros(2 * clips.RATE, np.int16)
        clips.write_clips(clips.session_dir(tmp_path, name), 1, [(row, sound)])
    lines, _ = report.recorded_clips(tmp_path)
    # The sessions come in the order of their names: "new" is heard, "old" is not.
    assert report.recorded_report(lines, {"model": [scores(15), scores()]}) == [
        "new, at the desk, desk, heard: model 1 of 1",
        "old, at the desk, desk, heard: model 0 of 1",
    ]


def test_heard_from_the_start_until_one_second_after_the_end() -> None:
    # Score n is known at (n + 1) x 0.08 s. The word is from 0.8 s to 1.6 s.
    assert not report.heard(scores(8), 0.8, 1.6)  # 0.72 s
    assert report.heard(scores(10), 0.8, 1.6)  # 0.88 s
    assert report.heard(scores(31), 0.8, 1.6)  # 2.56 s
    assert not report.heard(scores(32), 0.8, 1.6)  # 2.64 s


@pytest.mark.parametrize(
    ("wakes", "result"),
    [
        (0, "0 false wakes in 24.0 hours (95% upper limit: 3.0 in 24 hours)"),
        (2, "2 false wakes in 24.0 hours"),
    ],
)
def test_media(tmp_path, monkeypatch, wakes: int, result: str) -> None:
    for half, sources in {
        "first": {"audioset_eval": 1200},
        "second": {"audioset_eval": 600, "fma": 240, "emilia_en": 600},
    }.items():
        for source, minutes in sources.items():
            folder = tmp_path / "media" / source / half
            folder.mkdir(parents=True)
            for number in range(minutes):
                (folder / f"{number:04d}.flac").touch()

    def pretend(model: Path, sounds: list[train.Media]) -> list[np.ndarray]:
        assert {path.parent.name for _, path in sounds} == {"second"}
        return [scores(3) if i < wakes else scores() for i in range(len(sounds))]

    monkeypatch.setattr(train, "score", pretend)
    assert report.media_report(tmp_path, Path("model.onnx")) == [
        result,
        "this second half: 24.0 hours (TV and video 10.0, podcasts 10.0, music 4.0)",
        "first half, which set the wake limit: 20.0 hours "
        + "(TV and video 20.0, no podcasts)",
    ]


def loudness_model(path: Path, gain: float) -> None:
    """A model whose score is the loudest sample of the 80 ms, times `gain`."""
    onnx = pytest.importorskip("onnx")
    make, number = onnx.helper, onnx.TensorProto.FLOAT
    graph = make.make_graph(
        [
            make.make_node("Abs", ["chunk"], ["size"]),
            make.make_node("ReduceMax", ["size"], ["loudest"], keepdims=0),
            make.make_node("Mul", ["loudest", "gain"], ["score"]),
        ],
        "loudness",
        [make.make_tensor_value_info("chunk", number, [1, 1280])],
        [make.make_tensor_value_info("score", number, [])],
        [make.make_tensor("gain", number, [], [gain])],
    )
    opset = [make.make_opsetid("", 17)]
    onnx.save(make.make_model(graph, opset_imports=opset, ir_version=8), path)


def beeps(seconds: float, *at: float, level: float) -> np.ndarray:
    """Silence with a sound of 80 ms at each of these times."""
    sound = np.zeros(round(seconds * clips.RATE), np.int16)
    for time in at:
        first = round(time * clips.RATE)
        sound[first : first + 1280] = round(level * 32768)
    return sound


def test_whole_report(tmp_path) -> None:
    dataset = pytest.importorskip("livekit_wakeword_bench.dataset")
    soundfile = pytest.importorskip("soundfile")
    data, home = tmp_path / "data", tmp_path / "home"
    home.mkdir()
    data.mkdir()
    loudness_model(data / "calcifer.onnx", 1.0)  # wakes from level 0.5
    loudness_model(data / "baseline.onnx", 0.8)  # wakes from level 0.625

    # Desk: levels 0.9, 0.55, 0.3. Other phrases: 0.9, 0.3. The session day1 is no test.
    for name, role, sounds in (
        ("day1", "train", [("wake", 0.9)]),
        ("day2", "test", [("wake", 0.9), ("wake", 0.55), ("wake", 0.3)]),
        ("day3", "test", [("other", 0.9), ("other", 0.3)]),
    ):
        for number, (kind, level) in enumerate(sounds, 1):
            row = line(kind, "at the desk", "desk") | {"role": role, "text": "x"}
            sound = beeps(2, 1.0, level=level)
            clips.write_clips(clips.session_dir(data, name), number, [(row, sound)])

    # Synthetic: 2 of 3 words are loud enough, and 1 of 2 other phrases.
    writer = dataset.ShardWriter(data / "voices", "test", clips.RATE)
    for number, (label, level) in enumerate(
        [(1, 0.9), (1, 0.6), (1, 0.4), (0, 0.9), (0, 0.4)]
    ):
        times = {"phrase_onset_s": 0.8, "phrase_offset_s": 1.6} if label else {}
        category = "positive" if label else "adversarial"
        meta = {"id": str(number), "label": label, "category": category, **times}
        writer.add(beeps(2, 1.0, level=level) / 32768, meta)
    writer.flush()

    # Second half: 3 sounds in 2 minutes, but two are less than 0.32 seconds apart.
    for half, number, at in (
        ("first", 0, [1, 5, 9]),
        ("first", 1, []),
        ("second", 0, [10, 10.24]),
        ("second", 1, [30]),
    ):
        folder = data / "media" / "fma" / half
        folder.mkdir(parents=True, exist_ok=True)
        sound = beeps(60, *at, level=0.7)
        soundfile.write(folder / f"{number:04d}.flac", sound, clips.RATE)

    # The made test set is small: tell report.py its size.
    # Its media has 2 files of music in each half.
    code = """
import report
report.train.CLIPS["test"] = (3, 2, 0)
report.train.MEDIA = {report.train.PODCASTS: 0, "audioset_eval": 0, "fma": 2 / 30}
report.main()
"""

    def start() -> str:
        models = [str(data / "calcifer.onnx"), "--compare", str(data / "baseline.onnx")]
        result = subprocess.run(
            [sys.executable, "-c", code, *models, "--data", str(data)],
            check=False,
            cwd=FOLDER,
            env={"PATH": os.environ["PATH"], "HOME": str(home), "HF_HUB_OFFLINE": "1"},
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        assert result.returncode == 0, result.stdout
        return result.stdout

    text = start()
    a, b = data / "calcifer.onnx", data / "baseline.onnx"
    for expected in (
        f"day2, at the desk, desk, heard: {a} 2 of 3, {b} 1 of 3",
        f"day3, at the desk, desk, false wakes on other phrases: {a} 1 of 2, {b} 1 of 2",
        "heard: 2 of 3\n",
        "false wakes on other phrases: 1 of 2\n",
        "2 false wakes in 0.0 hours\n",
    ):
        assert expected in text
    assert start() == text
    assert [path for path in home.rglob("*") if path.is_file()] == []
