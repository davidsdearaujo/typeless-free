# Which models, and why

Researched on 25 December 2026. Lower is better for every error rate.

## Speech

**Cohere Transcribe 2 is the best open model for both languages**, so the server uses it for both.

### Portuguese

Word error rate on the [Open ASR Leaderboard](https://huggingface.co/spaces/hf-audio/open_asr_leaderboard), version 1.21.0 (23 December 2026):

| Rank | Model | Portuguese | Open weights |
| ---: | --- | ---: | --- |
| 1 | **Cohere Transcribe 2** | **2.82%** | yes |
| 2 | ElevenLabs Scribe v2 | 2.90% | no |
| 3 | Azure Speech (09-2026) | 2.94% | no |
| 9 | TheWhisper large-v3-turbo | 3.62% | yes |
| 11 | Voxtral Small 24B | 3.77% | yes |
| 12 | Cohere Transcribe 2 Nano | 3.82% | yes |
| 21 | Whisper large-v3-turbo | 4.62% | yes |
| 26 | Parakeet Ultra | 4.88% | yes |

The leaderboard's Portuguese sets, FLEURS and MLS audiobooks, are both read speech. For spontaneous Brazilian speech, expect higher error rates from every model.

### English

Average word error rate over nine test sets, same leaderboard. Entity match is the share of names, numbers and identifiers written correctly (higher is better).

| Model | English | Entity match | Notes |
| --- | ---: | ---: | --- |
| aispeech-ASR-pro-1212 | 4.70% | 87.7% | An ensemble of several models |
| **Cohere Transcribe 2** | **4.97%** | 87.8% | Best single open model |
| TheWhisper large-v3-turbo | 5.65% | 83.1% | |
| Cohere Transcribe 2 Nano | 5.77% | 86.6% | About a fifth of the size |

### The exact files we run

The leaderboard tests the original models. These are the compressed files the server downloads, measured on FLEURS by [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) (catalog of release 0.6.0, 8-bit files):

| Model | Portuguese | English | Download |
| --- | ---: | ---: | ---: |
| **Cohere Transcribe 2** (default) | **3.54%** | 3.27% | 2.4 GB |
| Whisper large-v3 | 3.88% | 4.03% | 1.7 GB |
| Cohere Transcribe 2 Nano | 4.16% | 4.05% | 0.5 GB |
| Parakeet Ultra | 4.16% | 4.26% | 0.7 GB |
| Qwen3-ASR 1.7B | 4.37% | **3.23%** | 2.2 GB |

Qwen3-ASR is ahead by 0.04 points on English here, which is within the noise, and behind on the leaderboard.

### TinyASR

Added on 29 December 2026. [TinyASR](https://github.com/dkaraush/tinyasr) is a separate engine with very small models. Clients use it when the server is out of reach, and it can be picked on the server too. It is not the default there. We ran it and the default through our own server on the same FLEURS test recordings, with the language detected automatically:

| Model | English (207 clips) | Portuguese (126 clips) | Download |
| --- | ---: | ---: | ---: |
| **Cohere Transcribe 2** (default) | **3.83%** | **3.98%** | 2.4 GB |
| TinyASR | 9.54% | 8.12% | 0.03 GB |

We only removed case and punctuation before scoring, so these figures are stricter than published ones and should not be compared with the tables above. TinyASR's authors report 7.8% for English and 6.5% for Portuguese.

- On an Apple M3 Max, TinyASR took about 0.2 to 0.4 seconds per clip using only the CPU. Cohere took 0.4 to 0.6 seconds using the GPU.
- TinyASR can be nudged towards the names in the dictionary, which Cohere cannot. With synthetic voices, that raised the names spelled correctly from 20 to 27 out of 48.
- It works in one language per recording, so a language switch in the middle of a recording is not followed.
- It has no "clean" mode. Fillers are only removed by the Smart clean-up.
- On clients, its own small detector picks the language. Between English and Portuguese, it was right for all 226 FLEURS clips, and for 221 of them after hearing one second of speech.
- It took very quiet recordings for silence. The server raises their volume first.

### Why Cohere fits dictation

Three more things made Cohere the right fit for dictation:

- It has a "clean" mode that leaves out fillers and stutters.
- Its authors report no output at all on clips without speech. Many models invent text there.
- It handles English words inside Portuguese sentences. In our test, "me avisar no Slack" came out right with the full model, but not with Nano or Parakeet.

Its weak spots: it takes no custom vocabulary, so the dictionary is applied afterwards, and it detects languages less reliably in clips under 4 seconds. For those, the server first runs a small language detector limited to the languages you picked.

## Language model

No public benchmark covers dictation clean-up, so we compared three small models on 21 English and Portuguese prompts written for this project. That is a small sample: treat it as a sanity check, not a benchmark.

| Model | Result | Download |
| --- | --- | ---: |
| **Gemma 4 E4B** (default) | Every clean-up usable, with one dropped "and". Followed the reply format every time | 5.2 GB |
| Qwen3.5 4B | Every clean-up usable, with one missed "new line". Slower, and often broke the format in "ask" mode | 2.7 GB |
| Gemma 4 E2B (not offered) | Missed a self-correction, ignored "new line", and translated a Portuguese question into English | 3.3 GB |

All three left some self-corrections in translations, so the server cleans the text up first and translates the result.

Small models sometimes answer a dictated question instead of cleaning it up. The server checks that most of the output's words were actually spoken, and otherwise returns the plain transcript.
