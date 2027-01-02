# The wake word model

`calcifer.onnx` hears the word "calcifer". `hearth-wake` uses it.

LiveKit made the base model, the encoder `standard` of `livekit-wakeword` 2.2.0. This
project changed it: `training/wake-word/train.py` trained it on the word "calcifer".
`LICENSE` and `NOTICE` are those of LiveKit. Both apply to this model.

All training clips of the word are synthetic voices from LiveKit Cloud, and copies of
them with other lengths from Rubber Band 4.0.0. No recording of a person from this
project is in the training.

SHA-256: `ab0c74a071265cc740e76d4d68708fb1ea464765106888164d1805438a611a1c`

Trained on 2027-01-01 with `livekit-wakeword` 2.2.0, `livekit-wakeword-bench` 0.1.4 and
torch 2.16.0. Results on sound that the training did not use:

| Test | Result |
| --- | --- |
| "calcifer" from synthetic voices, most with noise | 267 of 300 heard |
| Similar words and sentences | 2 of 400 gave a wake |
| TV, video, music, speeches and podcasts | 0 wakes in 25 hours |
| Words stretched to 1.4 to 2.5 seconds | 117 of 128 heard |

These results use the limit 0.5, which the training sets. For now `hearth-wake` uses
0.4, to hear more words that a sentence follows: 275 of 300 heard, 2 of 400 gave a
wake, and 1 wake in 25 hours.
