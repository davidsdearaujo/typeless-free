<img src="assets/icon.svg" width="64" height="64" alt="">

# typeless-free

Voice dictation in any app, like [Typeless](https://www.typeless.com/), running entirely on your own hardware. A Windows PC does the AI work, and every computer on your network can use it.

You talk, and polished text appears at your cursor:

| You say | You get |
| --- | --- |
| "Um, so I think we should, uh, meet on Tuesday, no wait, actually Wednesday at three p.m. to discuss the budget." | So I think we should meet on Wednesday at 3 p.m. to discuss the budget. |
| "Preciso comprar as seguintes coisas: primeiro, arroz, segundo, feijão, e terceiro, café." | Preciso comprar as seguintes coisas:<br>1. Arroz<br>2. Feijão<br>3. Café |

## Set up

**On the Windows PC (server)**

1. Run `typeless-server.exe`. The first start downloads about 7.6 GB of models from Hugging Face.
2. When Windows asks, allow it on **private networks**.
3. It prints a server link such as `http://192.168.1.10:4890`. Open `http://localhost:4890` to see progress and change models.

To start it with Windows, run `typeless-server.exe --autostart on` once.

**On every computer you dictate from (client)**

1. Run `typeless-free.exe`, or `typeless-free.app` on a Mac. The Windows PC can be a client too.
2. Speech is recognized on this computer at first. To use the server, pick **Automatic** in the settings, then click **Find server** or paste the server link. The tray icon opens the settings at any time.
3. On a Mac, allow Accessibility and Microphone when asked.

The programs are not code-signed. Windows SmartScreen shows a warning on first run (More info → Run anyway). On a Mac, right-click the app and choose Open.

## Use

The shortcut key is Right Alt (Right Option on a Mac). You can change it in the settings.

| Keys | Effect |
| --- | --- |
| Tap Right Alt | Start dictating. Tap again to finish |
| Hold Right Alt | Dictate while held |
| Right Alt + Shift | Translate what you say |
| Right Alt + Space | Ask a question, or say how to change the selected text |
| Esc | Cancel |

AltGr characters keep working: pressing any other key with Right Alt cancels the dictation.

The settings also hold the languages you speak, a dictionary for names and jargon, the clean-up level, a personal style and, if you turn it on, your history. If the server cannot be reached, the recording is kept and you can retry it from History.

## Where speech is recognized

Each client chooses this in its settings:

| Setting | What happens |
| --- | --- |
| **Automatic** | The server does the work. If it cannot be reached or fails, dictation continues on this computer and a notice tells you |
| **Server** | Always the server, which is the most accurate |
| **This computer** (default) | Works offline. If you set a server link before picking this, only text is sent there, for the Smart clean-up, translation and questions |

"This computer" uses [TinyASR](https://github.com/dkaraush/tinyasr) (Apache 2.0). It needs no GPU, but makes at least twice as many mistakes as the server's default model. The client downloads it once from Hugging Face, about 38 MB for English and Portuguese. Without the server there is no Smart clean-up, translation or "ask".

## Models

| Job | Default | License |
| --- | --- | --- |
| Speech, English and Portuguese | [Cohere Transcribe 2](https://huggingface.co/CohereLabs/cohere-transcribe-2.0) | Apache 2.0 |
| Clean-up, translation, questions | [Gemma 4 E4B](https://huggingface.co/google/gemma-4-E4B-it-qat-q4_0-gguf) | Apache 2.0 |

TinyASR can also run on the server: pick it as the speech model on the dashboard. That is only worth it on a PC too slow for the other models.

One speech model won both languages. You can still give each language its own on the dashboard. [docs/MODELS.md](docs/MODELS.md) has the research.

The server uses any GPU with a Vulkan driver (NVIDIA, AMD or Intel) and falls back to the CPU. The defaults need roughly 6 GB of GPU memory. With less, pick Qwen3.5 4B as the language model. Without a GPU, pick Cohere Transcribe 2 Nano (or TinyASR on a slow PC) and turn the language model off, or use the Light clean-up. The CPU has to support AVX2, which nearly every PC since 2013 does.

To use another model, set its id in `server.json` to `owner/repo/file.gguf`. It has to be a format that transcribe.cpp (speech) or llama.cpp (language) can load. The [other TinyASR language packs](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models) work too, for example `TelegramMessenger/TinyASR/models/fr-de.tzf.gz`.

## Privacy

Audio and text only travel between your computers, and the server stores neither. The internet is used once per model, to download it. Your history is only kept if you turn it on, and stays on the computer you dictated on.

Each client can also keep the text of its dictations, never the audio, so that you can train a custom model later. This is off until you turn it on in the Training tab of the settings, where you can also review, correct and delete them. [docs/TRAINING.md](docs/TRAINING.md) explains the file.

By default, anyone on your network can use the server, and traffic is plain HTTP. On a shared network, start it with `--token <secret>` and enter the same token in each client. Do not expose the port to the internet.

## Limits

- "Ask" answers from the model's own knowledge. It cannot search the web, unlike Typeless.
- There are no phone apps.
- A recording stops after 10 minutes.
- Linux clients have to be built from source with `cargo build --release -p client`. That code compiles but has not been tried on a real machine. Your user needs access to `/dev/input` for the shortcut key.

## Build

Everything is built from a Mac with Rust, CMake and the Xcode command line tools:

```sh
scripts/cross-windows.sh   # dist/windows: typeless-server.exe, typeless-free.exe
scripts/build-macos.sh     # dist/macos: typeless-free.app, typeless-server
cargo test --release -p server -p client
```

How the pieces fit together:

```
client (hotkey, microphone, paste, TinyASR)  --HTTP-->  server (API, downloads, dashboard)
                                                 ├── engine-stt   transcribe.cpp, TinyASR
                                                 └── engine-llm   llama.cpp
```

The two engines are separate programs embedded in the server executable, because transcribe.cpp and llama.cpp each bundle their own incompatible copy of ggml. It also means a GPU driver crash only restarts an engine.
