"""Record the prompts of prompts.txt from all connected microphones at once."""

import argparse
import json
import os
import select
import shlex
import shutil
import signal
import subprocess
import sys
import termios
import textwrap
import time
import tty
from collections.abc import Callable
from datetime import datetime
from pathlib import Path

import numpy as np

import clips

PROMPTS = Path(__file__).with_name("prompts.txt")
WAKE_WORD = "calcifer"
PLACES = {
    "desk": "Sit at the desk",
    "across the room": "Stand across the room",
    "door": "Stand at the door",
}
MARGIN = 0.5  # seconds of sound that a clip keeps before and after the phrase
KEPT = 60 * clips.RATE * 2  # bytes: a take keeps its last 60 seconds
STALL = 3.0  # seconds without sound after which an arecord counts as stopped
AGREE = 0.15  # seconds that the times of the same phrase can differ between microphones
MOUSE_ON, MOUSE_OFF = "\x1b[?1000h\x1b[?1006h", "\x1b[?1006l\x1b[?1000l"
CLICK = "\x1b[<0;"  # the terminal sends this for the left button, and M or m at the end
PAUSE = 1.0  # seconds of silence that end a take; a shorter pause is inside the phrase
PRESS = 0.4  # seconds until the sound of a key or the mouse is over
SHOWN = 2.0  # seconds that the result of a take stays on the screen
WALK = 8  # seconds to walk to another place
# Without these, a node that is gone means the default microphone, with no error.
NO_FALLBACK = {
    "PIPEWIRE_PROPS": "{ node.dont-fallback = true, node.dont-reconnect = true }"
}
# Each letter is 5 rows of 5 dots, the leftmost dot is the highest bit.
LETTERS = {
    "a": (14, 17, 31, 17, 17),
    "b": (30, 17, 30, 17, 30),
    "c": (15, 16, 16, 16, 15),
    "d": (30, 17, 17, 17, 30),
    "e": (31, 16, 30, 16, 31),
    "f": (31, 16, 30, 16, 16),
    "g": (15, 16, 19, 17, 15),
    "h": (17, 17, 31, 17, 17),
    "i": (31, 4, 4, 4, 31),
    "j": (7, 2, 2, 18, 12),
    "k": (17, 18, 28, 18, 17),
    "l": (16, 16, 16, 16, 31),
    "m": (17, 27, 21, 17, 17),
    "n": (17, 25, 21, 19, 17),
    "o": (14, 17, 17, 17, 14),
    "p": (30, 17, 30, 16, 16),
    "q": (14, 17, 21, 18, 13),
    "r": (30, 17, 30, 18, 17),
    "s": (15, 16, 14, 1, 30),
    "t": (31, 4, 4, 4, 4),
    "u": (17, 17, 17, 17, 14),
    "v": (17, 17, 17, 10, 4),
    "w": (17, 17, 21, 27, 17),
    "x": (17, 10, 4, 10, 17),
    "y": (17, 10, 4, 4, 4),
    "z": (31, 2, 4, 8, 31),
    ",": (0, 0, 0, 4, 8),
    " ": (0, 0, 0, 0, 0),
}


class Microphone:
    """One arecord that runs for the whole session."""

    def __init__(self, node: str, name: str) -> None:
        self.name = name
        self.sound = bytearray()
        self.dropped = 0  # samples of this take that `sound` no longer holds
        self.heard_at = time.monotonic()
        # One command for PipeWire 1.0.5 and 1.6: pw-record has no raw mode in 1.0.5.
        command = [
            "arecord",
            "--quiet",
            "--device",
            f'pipewire:NODE="{node}"',
            "--file-type",
            "raw",
            "--format",
            "S16_LE",
            "--rate",
            str(clips.RATE),
            "--channels",
            "1",
        ]
        try:
            self.process = subprocess.Popen(
                command, stdout=subprocess.PIPE, env={**os.environ, **NO_FALLBACK}
            )
        except FileNotFoundError:
            sys.exit("arecord is not installed. It is part of alsa-utils.")
        assert self.process.stdout
        self.fd = self.process.stdout.fileno()

    def read(self) -> None:
        data = os.read(self.fd, 65536)
        if not data:
            sys.exit(
                f"arecord for {self.name} stopped with exit code {self.process.wait()}."
            )
        self.sound += data
        old = max(0, len(self.sound) - KEPT) // 2 * 2
        del self.sound[:old]
        self.dropped += old // 2
        self.heard_at = time.monotonic()

    def samples(self) -> clips.Samples:
        return np.frombuffer(
            bytes(self.sound[: len(self.sound) // 2 * 2]), dtype=np.int16
        )

    def received(self) -> int:
        """The samples that have arrived since the take started."""
        return self.dropped + len(self.sound) // 2

    def bars(self) -> str:
        """The level of the last 0.5 seconds, one bar for each 0.1 seconds."""
        recent = self.samples()[-clips.RATE // 2 :] / 32768
        bars = ""
        for block in np.array_split(recent, 5):
            level = 10 * np.log10(np.mean(block**2) + 1e-9) if len(block) else -90.0
            bars += "▁▂▃▄▅▆▇█"[int(np.clip((level + 60) / 6, 0, 7))]
        return bars


def connected() -> list[tuple[str, str]]:
    """(node name, short name) of each microphone. Speaker monitors are not sources."""
    try:
        dump = subprocess.run(["pw-dump"], capture_output=True, check=True, text=True)
    except FileNotFoundError:
        sys.exit("pw-dump is not installed. It is part of PipeWire.")
    found = []
    for item in json.loads(dump.stdout):
        props = (item.get("info") or {}).get("props") or {}
        if props.get("media.class") != "Audio/Source":
            continue
        label = (
            props.get("node.nick")
            or props.get("node.description")
            or props["node.name"]
        )
        name = "-".join(
            "".join(c if c.isalnum() else " " for c in label.lower()).split()
        )
        found.append((props["node.name"], name))
    names = [name for _, name in found]
    if len(set(names)) < len(names):
        sys.exit(f"Two microphones have the same name: {', '.join(names)}. Unplug one.")
    return found


def listen(microphones: list[Microphone], seconds: float, keys: bool) -> str:
    """Read the microphones for `seconds`. With `keys`, return early with a pressed key,
    or with "click".
    """
    end = time.monotonic() + seconds
    while (left := end - time.monotonic()) > 0:
        sources = [m.fd for m in microphones] + ([sys.stdin.fileno()] if keys else [])
        ready = select.select(sources, [], [], left)[0]
        for microphone in microphones:
            if microphone.fd in ready:
                microphone.read()
            elif time.monotonic() - microphone.heard_at > STALL:
                sys.exit(f"arecord for {microphone.name} stopped sending sound.")
        if sys.stdin.fileno() in ready:
            text = os.read(sys.stdin.fileno(), 64).decode(errors="replace")
            if text.startswith(CLICK):
                return "click" if "M" in text else ""
            return text[0].lower()
    return ""


def start_take(microphones: list[Microphone]) -> None:
    """Forget all sound up to now, also what still waits in the pipes."""
    while ready := select.select([m.fd for m in microphones], [], [], 0)[0]:
        for microphone in microphones:
            if microphone.fd in ready:
                microphone.read()
    for microphone in microphones:
        microphone.sound.clear()
        microphone.dropped = 0


def draw(lines: list[str]) -> None:
    print("\x1b[H\x1b[2J" + "\n".join(lines), flush=True)


def big(text: str, width: int) -> list[str]:
    """`text` in large letters on lines of at most `width` characters."""
    # Twice as wide if the whole text then fits on one line.
    dot = 2 if len(text) * 12 <= width else 1
    rows = []
    for words in textwrap.wrap(text.lower(), width // (6 * dot)):
        for row in range(5):
            bits = "0".join(f"{LETTERS[letter][row]:05b}" for letter in words)
            rows.append("".join(("█" if bit == "1" else " ") * dot for bit in bits))
        rows.append("")
    return rows


def wait_for_key(
    microphones: list[Microphone],
    lines: list[str],
    keys: str,
    done: Callable[[], bool] = lambda: False,
) -> str:
    """Show `lines` and the live levels until one of `keys` is pressed or `done`.
    With a space in `keys`, a click counts too.

    Return the key, or "" if `done` ended the wait.
    """
    while not done():
        levels = "   ".join(f"{m.name} {m.bars()}" for m in microphones)
        draw([*lines[:-1], "", levels, lines[-1]])
        key = listen(microphones, 0.1, keys=True)
        if key and (key in keys or key == "click" and " " in keys):
            return key
    return ""


def after(seconds: float) -> Callable[[], bool]:
    """A test that is true once `seconds` from now have passed."""
    end = time.monotonic() + seconds
    return lambda: time.monotonic() >= end


def find_whole_phrase(samples: clips.Samples) -> tuple[float, float] | None:
    """clips.find_phrase, but a pause under PAUSE seconds does not cut the phrase.

    find_phrase gives the loudest stretch only. So put room noise over each stretch
    that it finds, ask again, and join the stretches that are close to the first.
    """
    found = clips.find_phrase(samples)
    if not found:
        return None
    size = clips.RATE // 10
    blocks = [samples[i : i + size] for i in range(0, len(samples) - size + 1, size)]
    noise = min(blocks, key=np.std)
    rest = samples.copy()
    start, end = found
    others = []
    for _ in range(8):
        first, last = (round(t * clips.RATE) for t in found)
        rest[first:last] = np.resize(noise, len(rest[first:last]))
        found = clips.find_phrase(rest)
        if not found:
            break
        others.append(found)
    for _ in others:
        for left, right in others:
            if left - end < PAUSE and start - right < PAUSE:
                start, end = min(start, left), max(end, right)
    return start, end


def finished(microphones: list[Microphone]) -> bool:
    """True once PAUSE seconds have passed since the phrase in each microphone."""
    trailing = []
    for microphone in microphones:
        samples = microphone.samples()
        if phrase := find_whole_phrase(samples):
            trailing.append(len(samples) / clips.RATE - phrase[1])
    return bool(trailing) and min(trailing) >= PAUSE


def ready(microphones: list[Microphone], head: list[str], away: bool) -> bool:
    """Wait until USER starts the take. False to stop."""
    space = f"[space] record in {WALK} seconds" if away else "[space] record"
    screen = [*head, "", "NOT RECORDING", f"[click] record   {space}   [q] stop"]
    key = wait_for_key(microphones, screen, " q")
    # The mouse can be with USER. The keyboard is at the desk, so give time to walk.
    if key == " " and away:
        for left in range(WALK, 0, -1):
            screen = [*head, "", f"Starts in {left}", "[q] stop"]
            if wait_for_key(microphones, screen, "q", after(1)) == "q":
                return False
    return key != "q"


def check(microphones: list[Microphone]) -> list[Microphone]:
    """The microphones that hear one spoken word. The others are stopped."""
    start_take(microphones)
    screen = [
        'Microphone check. Say one word, such as "hello".',
        "[space] done   [q] stop",
    ]
    if wait_for_key(microphones, screen, " q") == "q":
        return []
    listen(microphones, MARGIN, keys=False)
    heard = []
    for microphone in microphones:
        if clips.find_phrase(microphone.samples()):
            heard.append(microphone)
        else:
            microphone.process.terminate()
    if not heard:
        sys.exit("No microphone heard a word.")
    deaf = [m.name for m in microphones if m not in heard]
    if deaf:
        screen = [
            f"Left out, heard nothing: {', '.join(deaf)}",
            "[space] start   [q] stop",
        ]
        if wait_for_key(heard, screen, " q") == "q":
            return []
    return heard


def clearness(samples: clips.Samples, phrase: tuple[float, float]) -> float:
    """How far the phrase stands out from the quietest 0.1 seconds of the take."""
    size = clips.RATE // 10
    blocks = range(0, len(samples) - size + 1, size)
    noise = min(np.std(samples[i : i + size]) for i in blocks)
    first, last = (round(t * clips.RATE) for t in phrase)
    return float(np.std(samples[first:last]) / (noise + 1))


def store(
    microphones: list[Microphone], session: Path, number: int, line: dict
) -> tuple[list[str], str]:
    """Cut and store the phrase of each microphone.

    Return the microphones that heard none. In a test session they get a clip too, so
    that they count as not heard: then also return the name of the microphone whose
    times they got.
    """
    # A microphone can be behind the others. Wait until each one has all the sound up to
    # the end of the last phrase, and MARGIN more.
    ends = [
        phrase[1] + m.dropped / clips.RATE
        for m in microphones
        if (phrase := find_whole_phrase(m.samples()))
    ]
    stop = round((max(ends) + MARGIN) * clips.RATE) if ends else None
    while stop and any(m.received() < stop for m in microphones):
        listen(microphones, 0.1, keys=False)  # ends the program if one stays silent

    takes, offsets, heard = {}, {}, {}
    for m in microphones:
        takes[m.name] = m.samples()[: stop - m.dropped if stop else None]
        offsets[m.name] = m.dropped / clips.RATE  # seconds before the take's samples
        if phrase := find_whole_phrase(takes[m.name]):
            heard[m.name] = phrase
    missed = [name for name in takes if name not in heard]
    best = ""
    if heard:
        # A noisy microphone can find only the loud part of a word. So the clearest
        # phrase gives the measure for the others that heard the same time.
        clearest = max(heard, key=lambda name: clearness(takes[name], heard[name]))
        for name in takes:
            shift = offsets[clearest] - offsets[name]
            start, end = (time + shift for time in heard[clearest])
            if name in heard:
                own_start, own_end = heard[name]
                overlaps = own_start < end and start < own_end
                differs = max(abs(own_start - start), abs(own_end - end)) > AGREE
                if overlaps and differs:
                    heard[name] = (start, end)
            elif line["role"] == "test":
                heard[name] = (start, end)
                best = clearest
    stored = []
    for name, samples in takes.items():
        if name not in heard:
            continue
        start, end = heard[name]
        first = max(0, round((start - MARGIN) * clips.RATE))
        last = round((end + MARGIN) * clips.RATE)
        times = {
            "start": round(start - first / clips.RATE, 3),
            "end": round(end - first / clips.RATE, 3),
        }
        stored.append(({"microphone": name, **line, **times}, samples[first:last]))
    clips.write_clips(session, number, stored)
    return missed, best


def record(
    microphones: list[Microphone], session: Path, role: str, prompts: list[list[str]]
) -> None:
    done = {clips.clip_number(line["file"]) for line in clips.read_session(session)}
    for number, (place, manner, text) in enumerate(prompts, start=1):
        if number in done:
            continue
        width = shutil.get_terminal_size().columns
        head = [
            f"Clip {number} of {len(prompts)}          {PLACES[place]}",
            "",
            *big(text, width),
            "─" * width,
            *big(manner, width),
            f'    Say:   "{text}"     ({manner})',
        ]
        kind = "wake" if text == WAKE_WORD else "other"
        line = {"role": role, "kind": kind, "text": text, "place": place}
        while True:
            if not ready(microphones, head, place != "desk"):
                return
            # The sound of the press itself must not get into the take.
            listen(microphones, PRESS, keys=False)
            start_take(microphones)
            # A second press, as of a double click, must not end the take.
            termios.tcflush(sys.stdin, termios.TCIFLUSH)
            screen = [*head, "", "RECORDING", "[space] done   [r] again   [q] stop"]
            key = wait_for_key(
                microphones, screen, " rq", lambda: finished(microphones)
            )
            if key in (" ", "click"):
                listen(microphones, MARGIN, keys=False)
            if key in (" ", "click", ""):
                missed, best = store(microphones, session, number, line)
                result = f"Heard nothing: {', '.join(missed)}" if missed else "Saved."
                if best:
                    result += f". Kept, with the times of {best}."
                saved = {
                    clips.clip_number(entry["file"])
                    for entry in clips.read_session(session)
                }
                if len(missed) == len(microphones) and number in saved:
                    result += ". The earlier take stays."
                # A second press during the pause must not skip the result.
                termios.tcflush(sys.stdin, termios.TCIFLUSH)
                screen = [*head, "", result, "[space] next   [r] again   [q] stop"]
                # A take that no microphone heard stays until USER decides.
                heard = len(missed) < len(microphones)
                shown = after(SHOWN if heard else float("inf"))
                key = wait_for_key(microphones, screen, " rq", shown)
                if key in (" ", "click", ""):
                    break
            if key == "q":
                return


ENDING = (signal.SIGHUP, signal.SIGTERM)  # the terminal closed, or kill


def end_on_signals() -> None:
    """Make the signals in ENDING act like Ctrl-C."""

    def stop(number: int, frame: object) -> None:
        for other in ENDING:  # a second one must not stop the saving
            signal.signal(other, signal.SIG_IGN)
        raise KeyboardInterrupt

    for number in ENDING:
        signal.signal(number, stop)


def main() -> None:
    end_on_signals()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--role", choices=["train", "test"], default="train")
    parser.add_argument("--session", help="name of an earlier session to continue")
    parser.add_argument(
        "--data", type=Path, default=clips.DATA, help="default: %(default)s"
    )
    args = parser.parse_args()

    name = args.session
    if name is None:
        name = datetime.now().strftime("%Y-%m-%d-%H%M%S")
    session = clips.session_dir(args.data, name)
    roles = {line["role"] for line in clips.read_session(session)}
    if roles - {args.role}:
        sys.exit(f"Session {name} has the role {roles.pop()}. Add --role to match it.")
    rows = [
        row.split(" | ") for row in PROMPTS.read_text(encoding="utf-8").splitlines()
    ]
    prompts = [row[1:] for row in rows if row[0] == args.role]

    found = connected()
    if not found:
        sys.exit("No microphone is connected.")
    terminal = termios.tcgetattr(sys.stdin)
    microphones: list[Microphone] = []
    try:
        tty.setcbreak(sys.stdin)
        print(MOUSE_ON, end="")
        for node, short in found:
            microphones.append(Microphone(node, short))
        if heard := check(microphones):
            record(heard, session, args.role, prompts)
    except KeyboardInterrupt:
        pass
    finally:
        for microphone in microphones:
            microphone.process.terminate()
        # This fails if the terminal is closed, so it comes after the rest.
        print(MOUSE_OFF, end="", flush=True)
        termios.tcsetattr(sys.stdin, termios.TCSAFLUSH, terminal)
        if session.exists():
            print(f"\nSession {name} is in {session}")
            command = ["uv", "run", "record.py", "--role", args.role, "--session", name]
            command += ["--data", str(args.data)]
            print(f"Continue it with: {shlex.join(command)}")


if __name__ == "__main__":
    main()
