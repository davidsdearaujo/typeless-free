# Training your own model

Once you turn on **Save my text to train a custom model** in the client's Training tab, it saves the text of your dictations in one file, `dictations.jsonl`, with one JSON line per dictation. Open it from the client's settings: **Training → Open folder**. Your voice is never saved.

Every line pairs what you said with what should have been written. That is what a **language model** needs to learn your clean-up style, vocabulary and translations. A speech model needs audio, so it cannot be trained from this file.

## What is in it

| Field | Content |
| --- | --- |
| `transcription` | The words said: the input |
| `output` | The text wanted: the answer to learn |
| `reviewed` | `true` once you checked both in the Training tab |
| `model_transcription`, `model_output` | What the models said before your corrections |
| `speech_model`, `language_model` | Which models produced them. `language_model` is empty if no clean-up ran |
| `language` | Language code, such as `en` |
| `mode`, `cleanup`, `target_language` | `dictate`, `translate` or `ask`, and the settings used |
| `selection` | The text that was selected, for `ask` |
| `app`, `style`, `dictionary` | What else the model was told. The dictionary has one entry per line |
| `id` | When it was dictated, in milliseconds since 1970 |

Dictations that were cancelled, failed or had no speech are not saved. One that you retry from History is saved when it succeeds.

## Before you train

- **Review first.** A line that was not reviewed only contains what the model already does. Training on it teaches the model its own mistakes.
- **Keep some lines aside** and never train on them, so that you can measure whether the new model is really better.
- **Remove secrets.** A model can memorize passwords and private details. "Ask" lines also contain the text you had selected.

## Example

This turns reviewed dictations into the chat format that most fine-tuning tools read, with the same instructions the server uses. Put the files of all your computers next to each other, for example `desk.jsonl` and `laptop.jsonl`.

```python
from datasets import load_dataset

system = open("crates/server/prompts/cleanup.txt", encoding="utf-8").read()

data = load_dataset("json", data_files="*.jsonl", split="train")
data = data.filter(lambda r: r["reviewed"] and r["mode"] == "dictate" and r["cleanup"] == "smart")
data = data.map(
    lambda r: {
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": f"<transcript>{r['transcription']}</transcript>"},
            {"role": "assistant", "content": r["output"]},
        ]
    },
    remove_columns=data.column_names,
)
data.to_json("chat.json", force_ascii=False)
```

Start from Gemma 4 or Qwen3.5, because the server knows their formats. Convert the result to GGUF, put it on Hugging Face, and set its id as `language_model` in the server's `server.json` (see the [README](../README.md#models)).
