# Wake word "calcifer"

These tools train a model that hears the word "calcifer" in your voice. You record
clips, mix them with synthetic voices, and get one model file.

Your recorded sound stays on your computers. No step sends it to a service. The
synthetic voices come from LiveKit Cloud, which gets only the text to speak.

A model trained without recorded clips holds nothing of yours. It is
`models/calcifer.onnx` at the root of the repository. A model trained with recorded
clips is private, like the recordings. Keep it in `data/wake-word/models/`. Never add
recordings, or a model from recordings, to Git, and do not publish them.

Run all commands below in `training/wake-word/`. All tools keep their data in
`data/wake-word/` at the root of the repository, which Git ignores. Each tool
takes `--data FOLDER` to use another folder.

## Set up

You need:

- Linux on x86_64 with PipeWire.
- [uv](https://docs.astral.sh/uv/).
- `arecord` with the `pipewire` device, and `pw-dump` and `pw-play`. On Ubuntu,
  the packages are `alsa-utils`, `pipewire-alsa` and `pipewire-bin`.
- To train, `rubberband`. On Ubuntu, the package is `rubberband-cli`.

To record and to train, on a computer with an AMD Radeon RX 9070 XT:

```sh
uv sync --group train
```

This writes about 9 GB of packages to `.venv/`. The list of GPU packages in
`pyproject.toml` covers only that card and the processor graphics gfx1036. Another
card needs other packages there.

## Record

Make the terminal window large before you start: at least 33 rows at 80 columns.
In a smaller window the top of the screen is cut off.

```sh
uv run record.py --session train-1
```

The recorder uses all connected microphones at the same time. It first asks for one
word and leaves out each microphone that hears nothing. Then it shows 140 prompts.
Each prompt shows the text to say, and below it how to say it, both in large
letters.

No take starts by itself. Click the left mouse button or press space, wait until the
screen says `RECORDING`, then speak. The take ends by itself 1 second after you stop
speaking. The result stays on the screen for 2 seconds, and then the next prompt
comes.

For a prompt away from the desk, go to the place that the screen names. A click
starts the take at once, so take a wireless mouse with you. Space starts the take
after 8 seconds, so you have time to walk from the keyboard.

| Key | Effect |
| --- | --- |
| space or click | Start the take, end it now, or go to the next prompt |
| r | Record this prompt again |
| q | Stop. The clips you have are kept |

While the recorder runs, the terminal sends the mouse to it. To select text, hold
Shift in most terminals.

A cough or another noise also ends a take. Press r while the result is on the
screen.

"Heard nothing" names the microphones that found no phrase:

- All microphones: no clip is saved and the screen waits for you. If you were
  recording a prompt again, the earlier take stays.
- Some microphones in a training session: they get no clip of this prompt. A word
  that nobody can hear is a bad example for the training.
- Some microphones in a test session: the message ends with "Kept, with the times
  of" another microphone. Their sound is saved, so the report counts them as not
  heard unless the model hears the word.

The clips go to `data/wake-word/clips/train-1/`, one folder for each microphone,
with their times in `clips.jsonl`. To continue after a stop, run the same command
again. It starts at the first prompt that has no clip.

## Record the test session

On another day, record the 50 test prompts. The training never uses them, so the
report can show how well the model hears you.

```sh
uv run record.py --role test --session test-1
```

To continue this session, give `--role test` again. The clips go to
`data/wake-word/clips/test-1/`.

## Record on a second computer

A computer without the graphics card can record, for example where the finished
model will listen. There, install only the small packages:

```sh
git clone <repository-url> hearth
cd hearth/training/wake-word
uv sync
uv run record.py
```

Without `--session`, the session name is the date and time, so each session has a
new name. The recorder prints it at the end. Then copy the session to the first
computer:

```sh
session=<session-name>
first=<user>@<first-computer>
clips=<path-to-hearth>/data/wake-word/clips
ssh "$first" "mkdir -p $clips && test ! -e $clips/$session" &&
  scp -r "../../data/wake-word/clips/$session" "$first:$clips/" &&
  rm -r "../../data/wake-word/clips/$session"
```

The commands copy nothing if the folder is already on the first computer. They
remove the session from the second computer only after a complete copy. If a copy
stops in the middle, delete the partial folder on the first computer and run the
commands again.

Then add the session name to the sessions of `train.py fit`.

## Train

Run the steps in this order. Each step is safe to start again.

### 1. Listen to samples of the word

This step and the next one use the credit of your LiveKit Cloud account. They read
`LIVEKIT_URL`, `LIVEKIT_API_KEY` and `LIVEKIT_API_SECRET` from the environment.
Put the three lines `NAME=value` in a file outside the repository, and give it to
uv:

```sh
uv run --env-file <key-file> train.py samples
```

It writes about 8 clips to `data/wake-word/samples/`. Listen to them:

```sh
for f in ../../data/wake-word/samples/*.wav; do pw-play "$f"; done
```

Go on only if the word sounds right. A wrong pronunciation gives a model that
misses your word.

### 2. Make the synthetic voices

```sh
uv run --env-file <key-file> train.py voices --samples-ok
```

It asks for 1650 training clips and 700 test clips and writes them to
`data/wake-word/voices/`. If some requests fail, run it again. It asks only for
the missing speech. Speech that it got is also kept in
`~/.cache/livekit-wakeword/`.

### 3. Get the background sound

The podcasts need your consent to their terms at
<https://huggingface.co/datasets/amphion/Emilia-Dataset> and a login:

```sh
uv run hf auth login
uv run train.py media
```

It downloads about 48 hours of TV, music, speeches and podcasts to
`data/wake-word/media/`. The download cache is in `~/.cache/huggingface/`.
Without access to the podcasts, run `uv run train.py media --without-podcasts`.

### 4. Train the model

The training also gets a faster and a slower copy of each synthetic wake word and
similar phrase, from half to 2.5 times the length. No phrase is slowed to more than 1.9
seconds, and a longer one is not slowed at all. Without them, the model misses slow words.

A model without your clips, which can go into the repository. Train it to a new
file in the data folder, because `train.py` never replaces a file:

```sh
uv run train.py fit --out ../../data/wake-word/models/baseline.onnx
```

Read its report, as below, without `--compare`. Then copy it over the model in the
repository:

```sh
cp ../../data/wake-word/models/baseline.onnx ../../models/calcifer.onnx
```

A model with your clips, which stays private:

```sh
uv run train.py fit --session train-1 --out ../../data/wake-word/models/own.onnx
```

The training runs on the graphics card. Close games first. Each command writes the
model file that `--out` names, and never replaces a file. Copies of your clips for
the training go to `data/wake-word/cache/`. Downloads of pretrained parts go to
`~/.cache/livekit-wakeword/`; they hold no sound of yours.

## Read the report

The report needs the packages of the `train` group, as the training does.

```sh
uv run report.py ../../data/wake-word/models/own.onnx \
  --compare ../../data/wake-word/models/baseline.onnx
```

It prints how many words each model heard, for each test session, and the results on
synthetic voices and the false wakes in the second half of the background sound for
the first model. It needs steps 2 and 3. It writes no file.

## Delete your private data

This removes your recordings, the copies of clips, and all models in the data folder:

```sh
rm -r ../../data/wake-word
```

It also removes the synthetic voices and the background sound. To make the voices
again can use LiveKit credit. Delete the data folder on each computer where you
recorded. The caches in `~/.cache/` hold no sound of yours.

## Checks

These need no `train` group, no microphone and no graphics card:

```sh
uv sync --locked
uv run ruff check
uv run ruff format --check
uv run pyright
uv run pytest
```
