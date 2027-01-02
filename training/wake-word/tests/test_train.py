"""train.py with small made data and a pretend voice service. Nothing leaves this PC."""

import asyncio
import base64
import json
import os
import subprocess
import sys
import threading
from collections import Counter
from pathlib import Path

import numpy as np
import pytest

import clips
import report
import train

FOLDER = Path(train.__file__).parent
SECRET = "pretend-secret-pretend-secret-pretend"
LIVEKIT = {
    "LIVEKIT_URL": "ws://127.0.0.1:9",
    "LIVEKIT_API_KEY": "pretend-key",
    "LIVEKIT_API_SECRET": SECRET,
}


def run(home: Path, *arguments: str, **env: str) -> subprocess.CompletedProcess[str]:
    """Start Python in FOLDER with its own home folder and without a network login."""
    home.mkdir(exist_ok=True)
    return subprocess.run(
        [sys.executable, *arguments],
        check=False,
        cwd=FOLDER,
        env={
            "PATH": os.environ["PATH"],
            "HOME": str(home),
            "HF_HUB_OFFLINE": "1",
            "PYTHONDONTWRITEBYTECODE": "1",
            **env,
        },
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )


def marked(mark: int, seconds: float = 1.0) -> np.ndarray:
    """A sound that can be found again: all its samples are 100 x `mark`."""
    return np.full(round(seconds * clips.RATE), 100 * mark, np.int16)


def write_session(data: Path, name: str, role: str, wake: list[int], other: list[int]):
    for number, mark in enumerate(wake + other, 1):
        line = {
            "microphone": "desk",
            "role": role,
            "kind": "wake" if mark in wake else "other",
            "text": "Calcifer",
            "place": "at the desk",
            "start": 0.25,
            "end": 0.75,
        }
        clips.write_clips(clips.session_dir(data, name), number, [(line, marked(mark))])


def write_media(data: Path, half: str, seed: int) -> None:
    soundfile = pytest.importorskip("soundfile")
    folder = data / "media" / "fma" / half
    folder.mkdir(parents=True, exist_ok=True)
    random = np.random.default_rng(seed)
    for number in range(2):
        sound = random.normal(0, 0.05 * (number + 1), train.MEDIA_CLIP)
        soundfile.write(folder / f"{number:04d}.flac", sound, clips.RATE, "PCM_16")


def test_wakes_need_a_short_pause_between_them() -> None:
    def count(*frames: int) -> int:  # one score each 0.08 s, so 4 scores are 0.32 s
        scores = np.zeros(100)
        scores[list(frames)] = 0.5
        return train.wakes(scores, 0.5)

    assert count() == 0
    assert count(0, 4) == 1
    assert count(0, 5) == 2
    assert count(3, 6, 60, 99) == 3


def test_limit_allows_one_wake_in_each_24_hours() -> None:
    # The wakes by height: 9, then 8, then 7 (6 is less than 0.32 s after 9), then 5.
    first, second = np.full(200, -3.0), np.full(200, -3.0)
    first[[10, 13, 100]] = 9, 6, 7
    second[[50, 150]] = 8, 5
    scores = [first, second]
    assert train.choose_limit(scores, 23) == pytest.approx(9, abs=0.02)
    assert train.choose_limit(scores, 25) == pytest.approx(8, abs=0.02)
    assert train.choose_limit(scores, 49) == pytest.approx(7, abs=0.02)
    assert train.choose_limit(scores, 73) == pytest.approx(5, abs=0.02)
    assert train.choose_limit(scores, 23) > 9


def test_fit_refuses_test_sessions_missing_steps_and_existing_files(tmp_path) -> None:
    write_session(tmp_path, "day1", "train", [1], [2])
    write_session(tmp_path, "day2", "test", [3], [4])
    out = tmp_path / "model.onnx"
    with pytest.raises(SystemExit, match="day2 is not for training"):
        train.fit(tmp_path, out, ["day1", "day2"], "cpu")
    with pytest.raises(SystemExit, match="day3 is not for training"):
        train.fit(tmp_path, out, ["day1", "day3"], "cpu")
    with pytest.raises(SystemExit, match="step voices"):
        train.fit(tmp_path, out, ["day1"], "cpu")
    out.write_bytes(b"old model")
    with pytest.raises(SystemExit, match="exists"):
        train.fit(tmp_path, out, ["day1"], "cpu")
    assert out.read_bytes() == b"old model"


# Runs fit with all its parts except the training itself. It prints the training input.
FIT = """
import json, sys
from pathlib import Path
import train
from livekit.wakeword_train import data, loop

def pretend_training(start, speech, config, device):
    sets = data.load_clipsets(speech)
    print("INPUT", json.dumps({
        name: sorted(
            [round(int(s.audio[first]) / 100), int(start), int(end)]
            for first, start, end in zip(s.offsets, s.starts, s.ends)
        )
        for name, s in sets.items()
    }))
    return start

loop.train = pretend_training
train.CLIPS = {"train": (3, 2, 1), "test": (1, 1, 0)}  # the sets that the test makes
train.MEDIA = {train.PODCASTS: 0, "audioset_eval": 0, "fma": 2 / 30}  # 2 files each
train.stretched = lambda sound, factor, folder: sound  # keeps the mark
train.fit(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3:], "cpu")
"""


@pytest.fixture(scope="module")
def encoders(tmp_path_factory) -> str:
    """The starting model of the tool with random weights."""
    torch = pytest.importorskip("torch")
    tool = pytest.importorskip("livekit.wakeword_train.encoders")
    folder = tmp_path_factory.mktemp("encoders")
    torch.manual_seed(1)
    model = tool.build({"tier": "standard", "top": 2, "text_mode": "bytes"})
    tool.save_pretrained(model, folder / "standard", "standard")
    return str(folder)


def write_voices(data: Path, split: str, marks: dict[str, list[int]]) -> None:
    dataset = pytest.importorskip("livekit_wakeword_bench.dataset")
    writer = dataset.ShardWriter(data / "voices", split, clips.RATE)
    for category, numbers in marks.items():
        for mark in numbers:
            times = {"onset_s": 0.1, "offset_s": 0.9}
            if category != "speech":
                times |= {"phrase_onset_s": 0.1, "phrase_offset_s": 0.9}
            meta = {"id": f"{split}-{mark}", "category": category, **times}
            writer.add(marked(mark) / 32768, meta)
    writer.flush()


def test_copies_have_other_lengths_and_the_same_pitch(tmp_path) -> None:
    dataset = pytest.importorskip("livekit_wakeword_bench.dataset")
    bench = pytest.importorskip("livekit_wakeword_bench")
    time = np.arange(2 * clips.RATE) / clips.RATE
    tone = 0.5 * np.sin(2 * np.pi * 440 * time) * ((time >= 0.5) & (time < 1.5))
    writer = dataset.ShardWriter(tmp_path / "voices", "train", clips.RATE)
    for category in ("positive", "adversarial", "speech"):
        times = {"phrase_onset_s": 0.5, "phrase_offset_s": 1.5}
        writer.add(tone, {"id": category, "category": category, **times})
    writer.flush()

    copies = list(bench.WakeWordData(str(train.other_lengths(tmp_path)), split="train"))
    found = Counter(copy.meta["category"] for copy in copies)
    assert found == {"positive": 2, "adversarial": 2}
    for faster, slower in (copies[:2], copies[2:]):
        for copy, low, high in ((faster, 0.5, 1.0), (slower, 1.0, 1.9)):
            start, end = copy.meta["onset_s"], copy.meta["offset_s"]
            phrase = copy.meta["phrase_onset_s"], copy.meta["phrase_offset_s"]
            assert phrase == (start, end)
            assert low <= end - start <= high
            assert len(copy.audio) / clips.RATE == pytest.approx(
                2 * (end - start), 0.05
            )
            loud = np.flatnonzero(np.abs(copy.audio) > 0.25) / clips.RATE
            assert loud[0] == pytest.approx(start, abs=0.05)
            assert loud[-1] == pytest.approx(end, abs=0.05)
            middle = copy.audio[int(start * clips.RATE) : int(end * clips.RATE)]
            pitch = np.argmax(np.abs(np.fft.rfft(middle))) * clips.RATE / len(middle)
            assert pitch == pytest.approx(440, abs=5)


def test_fit(tmp_path, encoders) -> None:
    data, home = tmp_path / "data", tmp_path / "home"
    write_voices(
        data, "train", {"positive": [1, 2, 3], "adversarial": [4, 5], "speech": [6]}
    )
    write_voices(data, "test", {"positive": [41], "adversarial": [42]})
    write_session(data, "day1", "train", [11, 12], [13])
    write_session(data, "day2", "test", [21], [22])
    write_session(data, "trial", "train", [31], [32])
    write_media(data, "first", 1)
    write_media(data, "second", 2)

    def fit(name: str) -> str:
        env = {"LIVEKIT_WAKEWORD_ENCODERS": encoders}
        out = data / name
        result = run(home, "-c", FIT, str(data), str(out), "day1", "trial", **env)
        assert result.returncode == 0, result.stdout
        return result.stdout

    text = fit("a.onnx")
    used = json.loads(text.split("INPUT ")[1].splitlines()[0])
    marks = {name: [row[0] for row in rows] for name, rows in used.items()}
    assert marks == {  # each synthetic phrase also has a faster and a slower copy
        "positive": [1, 1, 1, 2, 2, 2, 3, 3, 3, 11, 11, 12, 12, 31, 31],
        "adversarial": [4, 4, 4, 5, 5, 5, 13, 13, 32, 32],
        "speech": [6],
    }
    # 0.25 s and 0.75 s, the times in clips.jsonl
    assert [11, 4000, 12000] in used["positive"]
    assert [13, 4000, 12000] in used["adversarial"]

    # In 2 minutes no wake is allowed, so the loudest moment stays just below 0.5.
    pytest.importorskip("onnxruntime")
    scores = train.score(
        data / "a.onnx", train.with_before(train.media_files(data, "first"))
    )
    assert [len(s) for s in scores] == [750, 750]  # 60 s / 80 ms
    assert 0.49 < max(s.max() for s in scores) < 0.5
    assert not list(data.glob("*.part"))

    # Only the second half and the test clips change: the limit in the file stays.
    write_media(data, "second", 3)
    write_session(data, "day2", "test", [23], [24])
    write_voices(data, "test", {"positive": [43], "adversarial": [44]})
    fit("b.onnx")
    assert (data / "b.onnx").read_bytes() == (data / "a.onnx").read_bytes()
    write_media(data, "first", 4)
    fit("c.onnx")
    assert (data / "c.onnx").read_bytes() != (data / "a.onnx").read_bytes()

    # All copies of the clips stay in the data folder, and Git ignores them.
    assert (data / "cache" / ".gitignore").read_text() == "*\n"
    assert [path for path in home.rglob("*") if path.is_file()] == []


def test_media_halves_have_no_common_sound(tmp_path, monkeypatch, capsys) -> None:
    tool = pytest.importorskip("livekit_wakeword_bench.media")
    errors = pytest.importorskip("huggingface_hub.errors")
    httpx = pytest.importorskip("httpx2")
    soundfile = pytest.importorskip("soundfile")
    started = []
    refused, length = True, 100

    def stream(source: str):
        started.append(source)
        if source == train.PODCASTS and refused:
            answer = httpx.Response(403, request=httpx.Request("GET", "http://test"))
            raise errors.GatedRepoError("refused", response=answer)
        base = {train.PODCASTS: 0, "audioset_eval": 100, "fma": 200}[source]
        # Items of 50 s. Item 5 comes again as item 60, which is in the second half.
        for number in range(length):
            mark = base + (5 if number == 60 else number) + 1
            yield marked(mark, 50) / np.float32(32768), "", ""

    def used(half: str) -> Counter:
        found = Counter()
        for path in train.media_files(tmp_path, half):
            values = soundfile.read(path, dtype="int16")[0] / 100
            found.update(np.unique(values).astype(int).tolist())
        return found

    monkeypatch.setattr(tool, "_stream", stream)
    monkeypatch.setattr(
        train, "MEDIA", {train.PODCASTS: 1, "audioset_eval": 1, "fma": 1}
    )
    with pytest.raises(SystemExit, match="without-podcasts"):
        train.media(tmp_path, podcasts=True)

    refused, length = False, 70  # 58 minutes: too short for the second half
    with pytest.raises(SystemExit, match="emilia_en has too little sound"):
        train.media(tmp_path, podcasts=True)
    assert not (tmp_path / "media").exists()

    length = 100
    train.media(tmp_path, podcasts=True)
    text = capsys.readouterr().out
    assert "first half: 1.5 hours" in text and "second half: 1.5 hours" in text
    assert "podcasts 0.5" in text
    first, second = used("first"), used("second")
    assert len(first) == 3 * 36  # 30 minutes are 36 items of 50 s
    assert len(second) == 3 * 36
    assert not first.keys() & second.keys()

    started.clear()
    train.media(tmp_path, podcasts=True)
    assert started == []

    # Without podcasts, another source fills their hour.
    monkeypatch.setattr(
        train, "MEDIA", {train.PODCASTS: 1, "audioset_eval": 0, "fma": 1}
    )
    other = tmp_path / "other"
    capsys.readouterr()
    train.media(other, podcasts=False)
    text = capsys.readouterr().out
    assert "first half: 1.0 hours (TV and video 0.5, music 0.5, no podcasts)" in text
    first = {
        p.relative_to(other / "media").parts[0]
        for p in train.media_files(other, "first")
    }
    assert first == {"audioset_eval", "fma"}


class VoiceService:
    """Answers as the speech service of LiveKit, with a short tone, and counts."""

    def __init__(self) -> None:
        self.web = pytest.importorskip("aiohttp.web")
        self.good: Counter[str] = Counter()
        self.refused: Counter[str] = Counter()
        self.refuse = 0  # refuse this many different requests, however often they come
        self._ready = threading.Event()
        threading.Thread(target=self._run, daemon=True).start()
        assert self._ready.wait(10)

    def _run(self) -> None:
        asyncio.run(self._serve())

    async def _serve(self) -> None:
        web = self.web
        app = web.Application()
        app.router.add_get("/tts", self._answer)
        runner = web.AppRunner(app)
        await runner.setup()
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        self.url = f"http://127.0.0.1:{runner.addresses[0][1]}"
        self._ready.set()
        await asyncio.Event().wait()

    async def _answer(self, request):
        socket = self.web.WebSocketResponse()
        await socket.prepare(request)
        said = []
        async for message in socket:
            packet = json.loads(message.data)
            if packet["type"] == "input_transcript":
                said.append({k: v for k, v in packet.items() if k != "session_id"})
            if packet["type"] != "session.flush":
                continue
            key = json.dumps([request.query_string, said], sort_keys=True)
            new = key not in self.good and key not in self.refused
            if (
                key in self.refused
                and self.refuse
                or new
                and len(self.refused) < self.refuse
            ):
                self.refused[key] += 1
                await socket.send_json({"type": "error", "message": "pretend failure"})
                break
            self.good[key] += 1
            seconds = np.arange(9600) / 24000
            tone = 8000 * np.sin(2 * np.pi * 300 * seconds)
            sound = base64.b64encode(tone.astype(np.int16).tobytes()).decode()
            names = {"session_id": "pretend"}
            await socket.send_json({"type": "session.created", **names})
            await socket.send_json({"type": "output_audio", "audio": sound, **names})
            await socket.send_json({"type": "done", **names})
        return socket


def write_noise_sources(home: Path) -> None:
    """A small stand-in for each noise and speech source that the tool downloads."""
    sources = pytest.importorskip("livekit_wakeword_bench.sources")
    soundfile = pytest.importorskip("soundfile")
    random = np.random.default_rng(0)
    cache = home / ".cache" / "livekit-wakeword" / "lkwb"
    for name, spec in sources.SOURCES.items():
        folder = sources.source_dir(cache, name)
        folder.mkdir(parents=True)
        lines = []
        for number, category in enumerate(["babble/a", "music/b", "office/c"]):
            sound = random.normal(0, 0.05, 5 * clips.RATE)
            if spec.kind == "rir":
                sound = np.zeros(1600)
                sound[0] = 0.9
            soundfile.write(folder / f"{number}.flac", sound, clips.RATE)
            item = {"source": name, "kind": spec.kind, "category": category}
            item |= {"name": f"{number}.flac", "duration_s": len(sound) / clips.RATE}
            lines.append(json.dumps(item) + "\n")
        (folder / "manifest.jsonl").write_text("".join(lines))


def test_voices(tmp_path) -> None:
    parquet = pytest.importorskip("pyarrow.parquet")
    data, home = tmp_path / "data", tmp_path / "home"
    write_noise_sources(home)
    service = VoiceService()

    def start(*arguments: str) -> subprocess.CompletedProcess[str]:
        env = {**LIVEKIT, "LIVEKIT_INFERENCE_URL": service.url}
        result = run(home, *arguments, "--data", str(data), **env)
        assert SECRET not in result.stdout and "pretend-key" not in result.stdout
        return result

    result = run(home, "train.py", "samples", "--data", str(data), LIVEKIT_URL="x")
    assert result.returncode != 0
    assert "Set LIVEKIT_API_KEY, LIVEKIT_API_SECRET in" in result.stdout

    result = start("train.py", "samples")
    assert result.returncode == 0, result.stdout
    files = sorted((data / "samples").glob("*.wav"))
    assert len(files) == 8
    assert all(str(path) in result.stdout for path in files)
    assert service.good.total() == 8

    # Nothing more is requested before the yes of USER, or for a wrong number of clips.
    result = start("train.py", "voices")
    assert result.returncode != 0 and "--samples-ok" in result.stdout
    code = "import train; train.SIMILAR.clear(); train.main()"
    result = start("-c", code, "voices", "--samples-ok")
    assert result.returncode != 0 and "Nothing requested" in result.stdout
    assert service.good.total() == 8

    # A stopped start keeps what it has. The next one asks only for the missing pieces.
    service.refuse = 3
    result = start("train.py", "voices", "--samples-ok")
    assert result.returncode != 0 and "incomplete" in result.stdout, result.stdout
    assert len(service.refused) == 3
    assert not (data / "voices").exists()

    service.refuse = 0
    before = service.good.copy()
    result = start("train.py", "voices", "--samples-ok")
    assert result.returncode == 0, result.stdout
    assert service.good - before == Counter(dict.fromkeys(service.refused, 1))
    assert set(service.good.values()) == {1}  # nothing was paid for twice

    def categories(split: str) -> Counter:
        files = sorted((data / "voices" / "data").glob(f"{split}-*.parquet"))
        rows = [r for f in files for r in parquet.read_table(f)["category"].to_pylist()]
        return Counter(rows)

    assert categories("train") == {"positive": 1000, "adversarial": 500, "speech": 150}
    assert categories("test") == {"positive": 300, "adversarial": 300, "speech": 100}

    before = service.good.total()
    result = start("train.py", "voices", "--samples-ok")
    assert result.returncode == 0 and "complete" in result.stdout
    assert service.good.total() == before

    # The finished voices open without the key and without the caches of this home.
    code = """
import sys
from pathlib import Path
import numpy as np
import report, train
train.score = lambda model, sounds: [np.ones(len(s) // 1280) for s in sounds]
print(report.synthetic_report(Path(sys.argv[1]), Path("model.onnx")))
"""
    result = run(tmp_path / "empty", "-c", code, str(data))
    assert "'heard: 300 of 300'" in result.stdout, result.stdout
    assert "'false wakes on other phrases: 400 of 400'" in result.stdout


def test_fit_refuses_a_session_twice(tmp_path) -> None:
    write_session(tmp_path, "day1", "train", [1], [2])
    with pytest.raises(SystemExit, match="more than once"):
        train.fit(tmp_path, tmp_path / "m.onnx", ["day1", "day1"], "cpu")


@pytest.mark.parametrize(
    ("split", "category"),
    [("train", "speech"), ("train", "adversarial"), ("test", "positive")],
)
def test_incomplete_voices_are_refused(
    tmp_path, monkeypatch, split: str, category: str
) -> None:
    monkeypatch.setattr(train, "CLIPS", {"train": (2, 2, 2), "test": (2, 2, 2)})
    for name in ("train", "test"):
        marks = {c: [1, 2] for c in ("positive", "adversarial", "speech")}
        if name == split:
            marks[category] = [1]
        write_voices(tmp_path, name, marks)
    (tmp_path / "media").mkdir()
    for start in (
        lambda: train.voices(tmp_path, True),
        lambda: train.fit(tmp_path, tmp_path / "m.onnx", [], "cpu"),
    ):
        with pytest.raises(SystemExit, match=f"not complete.*{split}"):
            start()
    if split == "test":
        monkeypatch.setattr(sys, "argv", ["report.py", "m", "--data", str(tmp_path)])
        with pytest.raises(SystemExit, match="not complete"):
            report.main()


def test_wakes_are_counted_over_the_files_of_a_source(tmp_path) -> None:
    files = [
        tmp_path / "media" / source / "first" / f"{number:04d}.flac"
        for source in ("fma", "voxpopuli_de")
        for number in (0, 1)
    ]
    scores = [np.zeros(750) for _ in files]
    scores[0][749] = scores[1][0] = 1.0  # one wake across two files
    scores[2][0] = scores[1][749] = 1.0  # two sources: two more
    streams = train.by_source(files, scores)
    assert [len(s) for s in streams] == [1500, 1500]
    assert sum(train.wakes(s, 0.5) for s in streams) == 3


@pytest.mark.parametrize(("first", "then"), [(False, True), (True, False)])
def test_a_source_with_other_hours_is_made_again(
    tmp_path, monkeypatch, first: bool, then: bool
) -> None:
    tool = pytest.importorskip("livekit_wakeword_bench.media")
    stopped = True

    def stream(source: str):
        if source == "fma" and stopped:
            raise KeyboardInterrupt
        for number in range(200):
            mark = (0 if source == "fma" else 1000) + number + 1000 * (source[0] == "e")
            yield marked(mark % 300 + 1, 50) / np.float32(32768) + mark * 1e-4, "", ""

    monkeypatch.setattr(tool, "_stream", stream)
    hours = {train.PODCASTS: 1, "audioset_eval": 1, "fma": 1}
    monkeypatch.setattr(train, "MEDIA", hours)
    with pytest.raises(KeyboardInterrupt):
        train.media(tmp_path, podcasts=first)
    stopped = False
    train.media(tmp_path, podcasts=then)
    assert len(train.media_files(tmp_path, "first")) == 90
    assert len(train.media_files(tmp_path, "second")) == 90


def test_session_given_twice_adds_to_the_list(monkeypatch) -> None:
    got = []
    monkeypatch.setattr(train, "fit", lambda *args: got.append(args[2]))
    options = ["--session", "a", "b", "--session", "a"]
    monkeypatch.setattr(sys, "argv", ["train.py", "fit", "--out", "m", *options])
    train.main()
    assert got == [["a", "b", "a"]]


def test_scores_of_media_files_are_those_of_one_sound(
    tmp_path, monkeypatch, encoders
) -> None:
    soundfile = pytest.importorskip("soundfile")
    pytest.importorskip("onnxruntime")
    export = pytest.importorskip("livekit.wakeword_train.export")
    tool = pytest.importorskip("livekit.wakeword_train.encoders")
    monkeypatch.setenv("LIVEKIT_WAKEWORD_ENCODERS", encoders)
    detector = tool.load_pretrained("standard").bake(train.WAKE_WORD).eval()
    export.export_streaming(detector, tmp_path / "m.onnx")

    random = np.random.default_rng(5)
    files, streams = [], []
    for source, count in (("fma", 3), ("voxpopuli_de", 1)):
        folder = tmp_path / source / "first"
        folder.mkdir(parents=True)
        parts = []
        for number in range(count):
            sound = random.normal(0, 3000 * (number + 1), train.MEDIA_CLIP)
            parts.append(sound.astype(np.int16))
            files.append(folder / f"{number:04d}.flac")
            soundfile.write(files[-1], parts[-1], clips.RATE, "PCM_16")
        streams.append(np.concatenate(parts))

    whole = train.score(tmp_path / "m.onnx", streams)
    apart = train.score(tmp_path / "m.onnx", train.with_before(files))
    assert [len(s) for s in apart] == [750] * 4
    np.testing.assert_allclose(np.concatenate(apart), np.concatenate(whole), atol=1e-5)
    raw = np.concatenate(train.raw_media_scores(detector, files))
    together = [train.raw_scores(detector, sound) for sound in streams]
    np.testing.assert_allclose(raw, np.concatenate(together), atol=1e-3)


def put_media(data: Path, sources: dict[str, int]) -> None:
    for source, count in sources.items():
        for half in ("first", "second"):
            folder = data / "media" / source / half
            folder.mkdir(parents=True)
            for number in range(count):
                (folder / f"{number:04d}.flac").touch()


@pytest.mark.parametrize(
    ("sources", "complete"),
    [
        ({"emilia_en": 2, "audioset_eval": 4, "fma": 2}, True),
        ({"audioset_eval": 6, "fma": 2}, True),
        ({"audioset_eval": 4, "fma": 2}, False),  # the podcasts are gone
        ({"emilia_en": 2, "audioset_eval": 4, "fma": 1}, False),
    ],
)
def test_only_a_full_media_folder_is_used(
    tmp_path, monkeypatch, sources: dict[str, int], complete: bool
) -> None:
    pytest.importorskip("livekit_wakeword_bench.media")
    hours = {train.PODCASTS: 2 / 30, "audioset_eval": 4 / 30, "fma": 2 / 30}
    monkeypatch.setattr(train, "MEDIA", hours)
    put_media(tmp_path, sources)
    if complete:
        train.media(tmp_path, podcasts=True)
        return
    (tmp_path / "voices").mkdir()
    monkeypatch.setattr(train, "check_voices", lambda *args: None)
    monkeypatch.setattr(sys, "argv", ["report.py", "m", "--data", str(tmp_path)])
    for start in (
        lambda: train.media(tmp_path, podcasts=True),
        lambda: train.fit(tmp_path, tmp_path / "m.onnx", [], "cpu"),
        report.main,
    ):
        with pytest.raises(SystemExit, match="media .* is not complete"):
            start()
