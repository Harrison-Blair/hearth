"""record.py as USER runs it, on a terminal. Only pw-dump and arecord are replaced."""

import os
import pty
import select
import shlex
import shutil
import signal
import subprocess
import sys
import termios
import time
from pathlib import Path

import numpy as np
import pytest

import clips
import record

FOLDER = Path(clips.__file__).parent
PROGRAMS = {"dump": "pw-dump", "record": "arecord"}
ROWS = [row.split(" | ") for row in (FOLDER / "prompts.txt").read_text().splitlines()]

FAKE_DUMP = """
import json
nodes = [("Audio/Source", "desk"), ("Audio/Source", "webcam"), ("Audio/Source", "empty jack"),
         ("Audio/Sink", "speaker")]
print(json.dumps([{"info": {"props": {
    "media.class": kind, "node.name": "node." + name.replace(" ", "_"), "node.nick": name,
}}} for kind, name in nodes]))
"""

# Sends thin room noise all the time, and the file <node>.play once when it appears.
FAKE_RECORD = """
import os, sys, time
import numpy as np
# Like arecord, it takes the node from the device name. It refuses any other form of
# the command that was checked with real PipeWire.
assert sys.argv[1:3] == ["--quiet", "--device"], sys.argv
assert sys.argv[4:] == "--file-type raw --format S16_LE --rate 16000 --channels 1".split()
device = sys.argv[3]
assert device.startswith('pipewire:NODE="') and device.endswith('"'), device
assert "node.dont-fallback = true" in os.environ["PIPEWIRE_PROPS"]
assert "node.dont-reconnect = true" in os.environ["PIPEWIRE_PROPS"]
node = device.split('"')[1]
play = os.path.join(os.environ["FAKE_SOUND"], node + ".play")
random = np.random.default_rng(0)
stall = os.path.join(os.environ["FAKE_SOUND"], node + ".stall")
while True:
    if os.path.exists(stall):  # sends nothing for this many seconds
        seconds = float(open(stall).read())
        os.remove(stall)
        time.sleep(seconds)
    if os.path.exists(play):
        sound = open(play, "rb").read()
        if sound == b"stop":
            sys.exit(1)
        sys.stdout.buffer.write(sound)
        os.remove(play)
    else:
        sys.stdout.buffer.write(random.normal(0, 100, 160).astype(np.int16).tobytes())
    sys.stdout.buffer.flush()
    time.sleep(0.05)
"""


def made(
    lead: float, seconds: float, pitch: float, level: float, tail: float = 0.6
) -> tuple[bytes, np.ndarray]:
    """Room noise with one tone in it after `lead` seconds. Also the tone alone."""
    random = np.random.default_rng(int(pitch))
    sound = random.normal(0, 100, round((lead + seconds + tail) * clips.RATE))
    first = round(lead * clips.RATE)
    t = np.arange(round(seconds * clips.RATE)) / clips.RATE
    sound[first : first + len(t)] += level * np.sin(2 * np.pi * pitch * t)
    sound = sound.astype(np.int16)
    return sound.tobytes(), sound[first : first + len(t)]


class Recorder:
    def __init__(
        self, tmp_path: Path, *arguments: str, programs: tuple = ("dump", "record")
    ):
        bin_dir = tmp_path / "bin"
        shutil.rmtree(bin_dir, ignore_errors=True)
        bin_dir.mkdir()
        for name, code in (("dump", FAKE_DUMP), ("record", FAKE_RECORD)):
            if name in programs:
                path = bin_dir / PROGRAMS[name]
                path.write_text(f"#!{sys.executable}\n{code}")
                path.chmod(0o755)
        self.sounds = tmp_path / "sounds"
        self.sounds.mkdir(exist_ok=True)
        (tmp_path / "home").mkdir(exist_ok=True)
        env = {"PATH": str(bin_dir), "HOME": str(tmp_path / "home"), "LANG": "C.UTF-8"}
        env["FAKE_SOUND"] = str(self.sounds)
        self.terminal, other = pty.openpty()
        self.process = subprocess.Popen(
            [
                sys.executable,
                str(FOLDER / "record.py"),
                "--data",
                str(tmp_path / "data"),
            ]
            + list(arguments),
            stdin=other,
            stdout=other,
            stderr=other,
            env=env,
        )
        os.close(other)
        self.output = b""

    def read(self) -> None:
        if select.select([self.terminal], [], [], 0.05)[0]:
            try:
                self.output += os.read(self.terminal, 65536)
            except OSError:  # the program has ended
                time.sleep(0.05)

    def see(self, *texts: str) -> str:
        """Wait until the newest screen holds all `texts`."""
        end = time.monotonic() + 15
        while time.monotonic() < end:
            self.read()
            screen = self.output.decode(errors="replace").split("\x1b[2J")[-1]
            if all(text in screen for text in texts):
                return screen
        raise AssertionError(
            f"never saw {texts}:\n{self.output[-1500:].decode(errors='replace')}"
        )

    def press(self, key: str) -> None:
        os.write(self.terminal, key.encode())

    def click(self) -> None:
        """The left button, as the terminal reports it: down, then up."""
        self.press("\x1b[<0;10;5M")
        time.sleep(0.1)
        self.press("\x1b[<0;10;5m")

    def take(self, *texts: str) -> str:
        """Start the take of the prompt whose screen holds `texts`, with space."""
        self.see(*texts, "NOT RECORDING")
        self.press(" ")
        return self.see(*texts, "[space] done")

    def play(self, **sounds: bytes) -> None:
        """Let the microphones hear these sounds now, all at the same time."""
        paths = [self.sounds / f"node.{name}.play" for name in sounds]
        for path, sound in zip(paths, sounds.values(), strict=True):
            path.with_suffix(".part").write_bytes(sound)
        for path in paths:
            path.with_suffix(".part").rename(path)
        end = time.monotonic() + 15
        while any(path.exists() for path in paths):
            assert time.monotonic() < end, f"nobody listens: {self.output[-500:]!r}"
            self.read()
        time.sleep(0.2)

    def end(self) -> int:
        end = time.monotonic() + 15
        while self.process.poll() is None and time.monotonic() < end:
            self.read()
        for _ in range(5):
            self.read()
        return self.process.wait(timeout=1)

    def start(self) -> None:
        """Pass the microphone check with the two real microphones."""
        self.see("Say one word")
        word = made(0.5, 0.4, 300, 2000)[0]
        self.play(desk=word, webcam=word)
        self.press(" ")
        self.see("Left out, heard nothing: empty-jack", "[space] start")
        self.press(" ")


@pytest.fixture
def recorders():
    started: list[Recorder] = []
    yield started
    for recorder in started:
        recorder.process.kill()
        recorder.process.wait()
        os.close(recorder.terminal)


def check_clip(session: Path, line: dict, tone: np.ndarray) -> None:
    """The file of the line holds `tone`, and the line says where it is in the file."""
    sound = clips.read_wav(session / line["file"])
    first = sound.tobytes().find(tone.tobytes())
    assert first >= 0, f"{line['file']} does not hold its sound"
    start = first / 2 / clips.RATE
    assert line["start"] == pytest.approx(start, abs=0.1)
    assert line["end"] == pytest.approx(start + len(tone) / clips.RATE, abs=0.1)
    assert (
        start > 0.3 and len(sound) / clips.RATE - start - len(tone) / clips.RATE > 0.3
    )


def test_a_session(tmp_path: Path, recorders: list) -> None:
    session = tmp_path / "data" / "clips" / "first"
    recorder = Recorder(tmp_path, "--session", "first")
    recorders.append(recorder)
    recorder.start()
    prompts = [row for row in ROWS if row[0] == "train"]

    # Two different sounds at the same time: the webcam's is quiet and 0.9 s later.
    screen = recorder.take(f"Clip 1 of {len(prompts)}", f'"{prompts[0][3]}"')
    # The word and the manner are both in large letters.
    for large in (prompts[0][3], prompts[0][2]):
        assert "\n".join(record.big(large, 80)) in screen.replace("\r", "")
    assert "desk ▁" in screen and "webcam ▁" in screen
    assert "speaker" not in screen and "empty-jack" not in screen
    desk, webcam = made(0.8, 0.65, 440, 3000), made(1.7, 0.5, 880, 600)
    recorder.play(desk=desk[0], webcam=webcam[0])
    recorder.press(" ")
    recorder.see("Clip 1 of", "Saved.")
    first = clips.read_session(session)
    assert [line["microphone"] for line in first] == ["desk", "webcam"]
    check_clip(session, first[0], desk[1])
    check_clip(session, first[1], webcam[1])
    assert {k: first[0][k] for k in ("role", "kind", "text", "place")} == {
        "role": "train",
        "kind": "wake",
        "text": "calcifer",
        "place": "desk",
    }

    # r replaces both clips.
    recorder.press("r")
    recorder.take("Clip 1 of")
    desk, webcam = made(1.5, 0.45, 600, 3000), made(0.4, 0.8, 1200, 600)
    recorder.play(desk=desk[0], webcam=webcam[0])
    recorder.press(" ")
    recorder.see("Clip 1 of", "Saved.")
    again = clips.read_session(session)
    assert [line["file"] for line in again] == ["desk/0001-2.wav", "webcam/0001-2.wav"]
    check_clip(session, again[0], desk[1])
    check_clip(session, again[1], webcam[1])

    # One microphone hears nothing: the screen says so, and USER goes on.
    recorder.press(" ")
    recorder.take("Clip 2 of")
    desk = made(0.8, 0.6, 500, 3000)
    recorder.play(desk=desk[0])
    recorder.press(" ")
    recorder.see("Clip 2 of", "Heard nothing: webcam")
    recorder.press(" ")
    recorder.take("Clip 3 of")
    recorder.press("q")
    assert recorder.end() == 0

    kept = clips.read_session(session)
    assert kept[:2] == again
    assert [line["file"] for line in kept[2:]] == ["desk/0002.wav"]
    check_clip(session, kept[2], desk[1])
    check_clip(session, kept[0], made(1.5, 0.45, 600, 3000)[1])

    # The same session goes on at its first missing prompt.
    recorder = Recorder(tmp_path, "--session", "first")
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 3 of", "NOT RECORDING")
    recorder.press("q")
    assert recorder.end() == 0
    assert clips.read_session(session) == kept

    # No file of sound outside the data folder.
    assert not list((tmp_path / "home").iterdir())


def test_the_test_role_has_its_own_list(tmp_path: Path, recorders: list) -> None:
    recorder = Recorder(tmp_path, "--role", "test", "--session", "later")
    recorders.append(recorder)
    recorder.start()
    prompts = [row for row in ROWS if row[0] == "test"]
    recorder.take(f"Clip 1 of {len(prompts)}")
    word = made(0.6, 0.6, 500, 3000)[0]
    recorder.play(desk=word, webcam=word)
    recorder.press(" ")
    recorder.see("Saved.")
    recorder.press("q")
    assert recorder.end() == 0
    session = tmp_path / "data" / "clips" / "later"
    assert {line["role"] for line in clips.read_session(session)} == {"test"}

    # A session has one role.
    recorder = Recorder(tmp_path, "--session", "later")
    recorders.append(recorder)
    assert recorder.end() == 1
    assert b"Session later has the role test" in recorder.output


def test_an_arecord_that_stops_ends_the_program(
    tmp_path: Path, recorders: list
) -> None:
    recorder = Recorder(tmp_path)
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 1 of")
    (recorder.sounds / "node.webcam.play").write_bytes(b"stop")
    assert recorder.end() == 1
    assert b"arecord for webcam stopped with exit code 1" in recorder.output


@pytest.mark.parametrize(
    ("programs", "missing"), [(("dump",), "record"), (("record",), "dump")]
)
def test_a_missing_program_ends_the_program(
    tmp_path: Path, recorders: list, programs: tuple, missing: str
) -> None:
    recorder = Recorder(tmp_path, programs=programs)
    recorders.append(recorder)
    assert recorder.end() == 1
    assert f"{PROGRAMS[missing]} is not installed".encode() in recorder.output
    assert b"Traceback" not in recorder.output


def seeded(tmp_path: Path, name: str, numbers: range) -> Path:
    """A session that already has a clip for each of these prompts."""
    session = tmp_path / "data" / "clips" / name
    for number in numbers:
        line = {"microphone": "desk", "role": "train"}
        clips.write_clips(session, number, [(line, np.zeros(10, np.int16))])
    return session


def wait(recorder: Recorder, seconds: float) -> None:
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        recorder.read()


def test_a_take_ends_by_itself_and_the_next_one_waits(
    tmp_path: Path, recorders: list
) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    screen = recorder.take("Clip 1 of", '"calcifer"')
    assert "█" in screen
    word = made(0.5, 0.6, 500, 3000, tail=1.5)
    recorder.play(desk=word[0], webcam=word[0])
    recorder.see("Clip 1 of", "Saved.")
    shown = time.monotonic()
    recorder.see("Clip 2 of", "NOT RECORDING", "[click] record", "[space] record")
    assert 1 < time.monotonic() - shown < 4
    wait(recorder, 2)
    recorder.see("Clip 2 of", "NOT RECORDING")
    session = tmp_path / "data" / "clips" / "s"
    stored = clips.read_session(session)
    assert len(stored) == 2
    for line in stored:
        check_clip(session, line, word[1])


def test_sound_before_the_press_is_not_saved(tmp_path: Path, recorders: list) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 1 of", "NOT RECORDING")
    early = made(0.5, 0.6, 900, 6000, tail=1.5)
    recorder.play(desk=early[0], webcam=early[0])
    wait(recorder, 2)
    recorder.see("Clip 1 of", "NOT RECORDING")
    session = tmp_path / "data" / "clips" / "s"
    assert clips.read_session(session) == []
    recorder.take("Clip 1 of")
    word = made(0.5, 0.6, 500, 3000, tail=1.5)
    recorder.play(desk=word[0], webcam=word[0])
    recorder.see("Clip 1 of", "Saved.")
    stored = clips.read_session(session)
    assert len(stored) == 2
    for line in stored:
        check_clip(session, line, word[1])
        assert (
            early[1].tobytes() not in clips.read_wav(session / line["file"]).tobytes()
        )


@pytest.mark.parametrize("start", ["space", "click"])
def test_the_sound_of_the_press_is_not_taken_as_the_word(
    tmp_path: Path, recorders: list, start: str
) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 1 of", "NOT RECORDING")
    if start == "space":
        recorder.press(" ")
    else:
        recorder.click()
    # Long and loud enough to be taken as the word.
    press = made(0.0, 0.2, 900, 8000, tail=0.02)
    recorder.play(desk=press[0], webcam=press[0])
    recorder.see("Clip 1 of", "[space] done")
    wait(recorder, 2)  # a take with a word in it ends after 1 second of silence
    recorder.see("Clip 1 of", "[space] done")
    word = made(0.5, 0.6, 500, 3000, tail=1.5)
    recorder.play(desk=word[0], webcam=word[0])
    recorder.see("Clip 1 of", "Saved.")
    session = tmp_path / "data" / "clips" / "s"
    stored = clips.read_session(session)
    assert len(stored) == 2
    for line in stored:
        check_clip(session, line, word[1])
        sound = clips.read_wav(session / line["file"]).tobytes()
        assert press[1].tobytes() not in sound


def test_a_second_press_at_once_does_not_end_the_take(
    tmp_path: Path, recorders: list
) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 1 of", "NOT RECORDING")
    recorder.click()
    recorder.click()
    recorder.see("Clip 1 of", "[space] done")
    wait(recorder, 1)
    recorder.see("Clip 1 of", "[space] done")


def test_a_click_works_like_space_at_the_desk(tmp_path: Path, recorders: list) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 1 of", "NOT RECORDING")
    recorder.click()
    recorder.see("Clip 1 of", "[space] done")
    word = made(0.6, 0.6, 500, 3000)[0]
    recorder.play(desk=word, webcam=word)
    recorder.click()  # ends the take
    recorder.see("Clip 1 of", "Saved.")
    recorder.click()  # goes to the next prompt, and does not start it
    recorder.see("Clip 2 of", "NOT RECORDING")
    wait(recorder, 1)
    recorder.see("Clip 2 of", "NOT RECORDING")


@pytest.mark.parametrize(("first", "second"), [(4000, 900), (900, 4000)])
def test_a_pause_does_not_cut_a_phrase(
    tmp_path: Path, recorders: list, first: float, second: float
) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")
    one = made(0.8, 0.5, 440, first, tail=0.7)
    two = made(0.0, 0.6, 880, second, tail=1.5)
    # The webcam gets as much sound as the desk, but no phrase.
    silence = [
        made(0.0, 0.0, 1, 0, tail=len(p[0]) / 2 / clips.RATE)[0] for p in (one, two)
    ]
    recorder.play(desk=one[0], webcam=silence[0])
    wait(recorder, 0.5)
    recorder.see("Clip 1 of", "[space] done")
    recorder.play(desk=two[0], webcam=silence[1])
    recorder.see("Clip 1 of", "Heard nothing: webcam")
    session = tmp_path / "data" / "clips" / "s"
    [line] = clips.read_session(session)
    sound = clips.read_wav(session / line["file"]).tobytes()
    starts = [sound.find(part[1].tobytes()) / 2 / clips.RATE for part in (one, two)]
    assert min(starts) >= 0
    assert line["start"] == pytest.approx(starts[0], abs=0.1)
    assert line["end"] == pytest.approx(starts[1] + 0.6, abs=0.1)


def test_a_take_goes_on_when_the_speaker_starts_again_after_a_pause() -> None:
    before, _ = made(0.5, 0.5, pitch=300, level=3000, tail=0)
    again, _ = made(0.86, 0.1, pitch=300, level=3000, tail=0)  # the next part begins
    sound = np.frombuffer(before + again, np.int16)
    phrase = record.find_whole_phrase(sound)
    assert phrase == pytest.approx((0.5, 1.96), abs=0.03)


def test_a_prompt_without_a_phrase_waits(tmp_path: Path, recorders: list) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")
    silence = made(0.0, 0.0, 1, 0, tail=3)[0]
    recorder.play(desk=silence, webcam=silence)
    wait(recorder, 3)
    recorder.see("Clip 1 of", "[space] done")
    recorder.press(" ")
    recorder.see("Heard nothing: desk, webcam")
    wait(recorder, 3)
    recorder.see("Clip 1 of", "Heard nothing: desk, webcam")


def at_the_first_prompt_across_the_room(
    tmp_path: Path, recorders: list
) -> tuple[Recorder, Path, str]:
    prompts = [row for row in ROWS if row[0] == "train"]
    room = next(n for n, row in enumerate(prompts, 1) if row[1] == "across the room")
    session = seeded(tmp_path, "s", range(1, room))
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    clip = f"Clip {room} of"
    recorder.see(clip, "NOT RECORDING", "[click] record", "record in 8 seconds")
    return recorder, session, clip


def test_away_from_the_desk_a_click_starts_at_once(
    tmp_path: Path, recorders: list
) -> None:
    recorder, session, clip = at_the_first_prompt_across_the_room(tmp_path, recorders)
    started = time.monotonic()
    recorder.click()
    recorder.see(clip, "[space] done")
    assert time.monotonic() - started < 3
    assert b"Starts in" not in recorder.output
    word = made(0.5, 0.6, 500, 3000, tail=1.5)
    recorder.play(desk=word[0], webcam=word[0])
    recorder.see(clip, "Saved.")
    check_clip(session, clips.read_session(session)[-1], word[1])


def test_away_from_the_desk_space_starts_after_a_countdown(
    tmp_path: Path, recorders: list
) -> None:
    recorder, session, clip = at_the_first_prompt_across_the_room(tmp_path, recorders)
    recorder.press(" ")
    started = time.monotonic()
    recorder.see("Starts in 8")
    # Sound during the walk is not part of the take.
    steps = made(0.2, 0.6, 300, 3000, tail=1.5)[0]
    recorder.play(desk=steps, webcam=steps)
    recorder.see(clip, "[space] done")
    assert 7 < time.monotonic() - started < 11
    word = made(0.5, 0.6, 500, 3000, tail=1.5)
    recorder.play(desk=word[0], webcam=word[0])
    recorder.see(clip, "Saved.")
    check_clip(session, clips.read_session(session)[-1], word[1])
    # A retake waits for a press too.
    recorder.press("r")
    recorder.see(clip, "NOT RECORDING", "record in 8 seconds")
    recorder.press("q")
    assert recorder.end() == 0


@pytest.mark.parametrize("end", ["q", signal.SIGTERM])
def test_the_mouse_reports_are_off_after_the_end(
    tmp_path: Path, recorders: list, end: str | int
) -> None:
    recorder = Recorder(tmp_path)
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 1 of", "NOT RECORDING")
    for on in (b"\x1b[?1000h", b"\x1b[?1006h"):
        assert on in recorder.output
    if isinstance(end, str):
        recorder.press(end)
    else:
        recorder.process.send_signal(end)
    assert recorder.end() == 0
    for mode in (b"\x1b[?1000", b"\x1b[?1006"):
        assert recorder.output.rfind(mode + b"l") > recorder.output.rfind(mode + b"h")


@pytest.mark.parametrize("width", [80, 200])
def test_every_prompt_fits_in_large_letters(width: int) -> None:
    for row in ROWS:
        for text in (row[2], row[3]):
            lines = record.big(text, width)
            assert lines
            assert max(map(len, lines)) <= width


@pytest.mark.parametrize("name", ["", "..", "../out", "/tmp/out"])
def test_a_wrong_session_name_stops_before_the_microphones(
    tmp_path: Path, recorders: list, name: str
) -> None:
    recorder = Recorder(tmp_path, "--session", name, programs=())
    recorders.append(recorder)
    assert recorder.end() == 1
    assert b"not a session name" in recorder.output
    assert not (tmp_path / "data").exists()


def test_a_retake_that_nobody_hears_keeps_the_saved_take(
    tmp_path: Path, recorders: list
) -> None:
    recorder = Recorder(tmp_path, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")
    word = made(0.6, 0.6, 500, 3000)[0]
    recorder.play(desk=word, webcam=word)
    recorder.press(" ")
    recorder.see("Saved.")
    session = tmp_path / "data" / "clips" / "s"
    saved = {p: p.read_bytes() for p in session.rglob("*") if p.is_file()}
    recorder.press("r")
    recorder.take("Clip 1 of")
    recorder.press(" ")
    recorder.see("Heard nothing: desk, webcam", "The earlier take stays.")
    recorder.press("q")
    assert recorder.end() == 0
    assert {p: p.read_bytes() for p in session.rglob("*") if p.is_file()} == saved


def test_a_test_session_has_a_clip_of_every_microphone(
    tmp_path: Path, recorders: list
) -> None:
    recorder = Recorder(tmp_path, "--role", "test", "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")
    # The webcam gets the word too quietly to be found.
    clear, quiet = made(0.8, 0.6, 500, 3000), made(0.8, 0.6, 700, 60)
    recorder.play(desk=clear[0], webcam=quiet[0])
    recorder.press(" ")
    recorder.see("Heard nothing: webcam", "times of desk")
    recorder.press("q")
    assert recorder.end() == 0
    session = tmp_path / "data" / "clips" / "s"
    desk, webcam = clips.read_session(session)
    assert (desk["microphone"], webcam["microphone"]) == ("desk", "webcam")
    assert (webcam["start"], webcam["end"]) == (desk["start"], desk["end"])
    sound = clips.read_wav(session / webcam["file"])
    at = sound.tobytes().find(quiet[1].tobytes()) / 2 / clips.RATE
    assert webcam["start"] == pytest.approx(at, abs=0.15)


def test_the_command_to_continue_names_the_data_folder(
    tmp_path: Path, recorders: list
) -> None:
    data = tmp_path / "other data"
    recorder = Recorder(tmp_path, "--data", str(data), "--role", "test")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")
    word = made(0.6, 0.6, 500, 3000)[0]
    recorder.play(desk=word, webcam=word)
    recorder.press(" ")
    recorder.see("Saved.")
    recorder.press("q")
    assert recorder.end() == 0
    (session,) = (data / "clips").iterdir()
    command = recorder.output.decode().split("Continue it with: ")[1].splitlines()[0]
    words = shlex.split(command)
    assert words[:3] == ["uv", "run", "record.py"]
    assert dict(zip(words[3::2], words[4::2], strict=True)) == {
        "--role": "test",
        "--session": session.name,
        "--data": str(data),
    }


@pytest.mark.parametrize("number", [signal.SIGHUP, signal.SIGTERM])
def test_a_signal_ends_the_recorder_like_ctrl_c(
    tmp_path: Path, recorders: list, number: int
) -> None:
    recorder = Recorder(tmp_path)
    recorders.append(recorder)
    recorder.start()
    recorder.see("Clip 1 of")
    recorder.process.send_signal(number)
    assert recorder.end() == 0
    assert b"Traceback" not in recorder.output
    # The terminal echoes and reads lines again.
    mode = termios.tcgetattr(recorder.terminal)[3]
    assert mode & termios.ICANON and mode & termios.ECHO


@pytest.mark.parametrize("role", ["train", "test"])
def test_a_quiet_end_of_the_word_is_kept_on_a_noisy_microphone(
    tmp_path: Path, recorders: list, role: str
) -> None:
    recorder = Recorder(tmp_path, "--role", role, "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")

    def heard(seed: int, noise: float) -> bytes:
        """A word from 0.8 s to 1.6 s: a loud part, then a quiet one."""
        sound = np.random.default_rng(seed).normal(0, noise, 3 * clips.RATE)
        for at, level, pitch in ((0.8, 4000, 500), (1.2, 300, 700)):
            t = np.arange(round(0.4 * clips.RATE)) / clips.RATE
            first = round(at * clips.RATE)
            sound[first : first + len(t)] += level * np.sin(2 * np.pi * pitch * t)
        return sound.astype(np.int16).tobytes()

    # In the noise of the webcam, the quiet part is not found.
    sent = {"desk": heard(1, 30), "webcam": heard(2, 200)}
    recorder.play(**sent)
    recorder.see("Saved.")
    recorder.press("q")
    assert recorder.end() == 0
    session = tmp_path / "data" / "clips" / "s"
    stored = clips.read_session(session)
    assert [line["microphone"] for line in stored] == ["desk", "webcam"]
    for line in stored:
        sound = clips.read_wav(session / line["file"]).tobytes()
        at = sent[line["microphone"]].find(sound) / 2 / clips.RATE
        assert at >= 0
        times = (at + line["start"], at + line["end"])
        assert times == pytest.approx((0.8, 1.6), abs=0.1)


def test_a_take_waits_for_a_microphone_that_is_behind(
    tmp_path: Path, recorders: list
) -> None:
    recorder = Recorder(tmp_path, "--role", "test", "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")
    (desk, desk_tone), (webcam, webcam_tone) = (
        made(0.8, 0.6, 500, 3000, tail=1.4),
        made(0.8, 0.6, 700, 3000, tail=1.4),
    )
    (recorder.sounds / "node.webcam.stall").write_text("1.5")
    recorder.play(desk=desk, webcam=webcam)
    recorder.see("Saved.")
    recorder.press("q")
    assert recorder.end() == 0
    session = tmp_path / "data" / "clips" / "s"
    first, second = clips.read_session(session)
    check_clip(session, first, desk_tone)
    check_clip(session, second, webcam_tone)


def test_a_microphone_that_stops_during_a_take_ends_the_program(
    tmp_path: Path, recorders: list
) -> None:
    recorder = Recorder(tmp_path, "--role", "test", "--session", "s")
    recorders.append(recorder)
    recorder.start()
    recorder.take("Clip 1 of")
    (recorder.sounds / "node.webcam.stall").write_text("60")
    recorder.play(desk=made(0.8, 0.6, 500, 3000, tail=1.4)[0])
    assert recorder.end() == 1
    assert b"webcam stopped sending sound" in recorder.output
    assert clips.read_session(tmp_path / "data" / "clips" / "s") == []
