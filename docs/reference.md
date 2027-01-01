# ServeMate reference

[Quick start](../README.md#quick-start) · [Build and test](build.md) · [App settings](apps.md)

## Connect an app

On the computer running ServeMate, request `GET /v1/status` from `http://127.0.0.1:47800` to see available models and providers. Local clients can use this address without a key. For a phone or another computer, [pair the device](#other-devices) first.

Read [the app settings guide](apps.md) to register a section and save its values. Use [the HTTP interface](#the-interface) to list available models, download one and send requests. Apps share the model files. Each app decides which models to show and when to offer an upgrade.

An app section stays available after the app closes. Remove it on the settings page to delete its saved preferences. Each app has its own keys for text, switches, choices and models. Controls that link to the server’s speech, cleanup or dictation settings change those shared settings.

Only pair devices you trust. Any paired device can read and edit app settings. An app ID groups preferences for display. It does not authenticate an app. Keep passwords, tokens and private records out of app settings.

## Commands

These examples assume the executable is on your path. From a source checkout, use `cargo run --locked --` in place of `servemate`. For example, `cargo run --locked -- models` lists the available models.

| Command                           | What it does                                    |
| --------------------------------- | ----------------------------------------------- |
| `servemate`                       | Runs the server                                 |
| `servemate status`                | Shows the key fingerprint and the providers     |
| `servemate key`                   | Shows the Server Key (`--new` replaces it)      |
| `servemate sign-in chatgpt`       | Signs in to ChatGPT in your browser             |
| `servemate sign-out chatgpt`      | Signs out                                       |
| `servemate sign-in antigravity`   | Signs in to Antigravity with a code from Google |
| `servemate sign-out antigravity`  | Signs out                                       |
| `servemate models`                | Lists the models that run on the computer       |
| `servemate download <model>`      | Downloads a model                               |
| `servemate remove <model>`        | Removes a model                                 |
| `servemate stop`                  | Stops the running server                        |

## Model downloads

Open **AI models** on the [settings page](http://127.0.0.1:47800) and choose a model to download. Check its size first. Apps and paired devices share the files on this computer. Each model has its own licence.

To try a speech model from a source checkout, run these commands one at a time. The download uses about 740 MB on Windows and Linux or 635 MB on macOS.

```sh
cargo run --locked -- models
cargo run --locked -- download fluid_speech_pro
cargo run --locked -- models
```

Wait for `downloaded` next to `fluid_speech_pro`. ServeMate checks the size and SHA-256 checksum before installing the files. To delete this model, run `cargo run --locked -- remove fluid_speech_pro`.

A download that loses its connection goes on from where it was, and gives up after five tries in a row, or about a minute, that bring nothing new. A model that is one file also goes on after a restart: start its download again. ServeMate keeps the unfinished file as `<file>.partial` in the `models/` folder until then. A cancel removes it, and so does a start of the server once it is over seven days old.

With the server running, clients can start a download with `POST /v1/models/{id}`, follow `downloading` in [the status](#the-status) and wait for `installed` to become true. Use `DELETE /v1/models/{id}` to cancel or remove it. [Catalogue updates](#model-updates) are separate from model downloads.

### Transcribe a sample

With the server running and Fluid Speech Pro downloaded, run this Python 3 example from the ServeMate folder. It reads the [sample recording](../resources/device-test/ATTRIBUTION.txt) and sends just the audio samples to the local server. The first request can take longer while ServeMate loads the model.

```python
import base64
import json
import urllib.request
import wave

with wave.open("resources/device-test/short.wav", "rb") as clip:
    audio = base64.b64encode(clip.readframes(clip.getnframes())).decode("ascii")

request = urllib.request.Request(
    "http://127.0.0.1:47800/v1/speech",
    data=json.dumps({"model": "fluid_speech_pro", "audio": audio}).encode(),
    headers={"Content-Type": "application/json"},
)
with urllib.request.urlopen(request) as response:
    print(json.load(response)["text"])
```

The sample prints `Where is my brother now?` on Windows. Punctuation may vary.

## Providers

**ChatGPT.** Run `servemate sign-in chatgpt` and approve the request in your browser. Usage counts against your ChatGPT plan. You can set a weekly limit for the server in ChatGPT under Settings → Usage.

**Claude Code.** Install [Claude Code](https://claude.com/product/claude-code) and sign in on the settings page, by following the prompts. ServeMate runs `claude auth login`, opens claude.ai, and you paste the code claude.ai shows. Running `claude auth login` yourself works too. The server never reads Claude's credentials. It runs the unmodified `claude` program with no tools, as you could from a terminal. Its models are the exact ones Claude Code says your account offers, asked about once an hour, in the order of the model list (`src/text/model_manifest.json`); a newer list can arrive in the signed catalogue. A model Claude Code offers that the list does not name yet is offered at once. The model you choose is the model that runs. Its default, the one used unless another is chosen, is the Opus the model list names. A newer one is offered beside it, and becomes the default with a newer list. A model that only some plans include is offered once Claude answered with it from your plan. Fast is offered on the models Claude Code says have it, and runs where your account can use it, unless you choose normal speed (`claude_fast`). How hard a plan's model thinks before it answers is `claude_effort` and `chatgpt_effort`: `low` (the usual), `medium`, `high`, `xhigh` or `max`.

**Antigravity.** Install [Antigravity](https://antigravity.google) and run `servemate sign-in antigravity`. Open the page it shows in any browser and sign in with Google. Google then shows a code: paste it back. The server never signs in to Google and never reads Antigravity's credentials. It runs the unmodified `agy` program with a folder of its own (`antigravity/` in the server's folder), so this sign-in is apart from the one in your own `agy`. Requests go to `agy acp`, which keeps running between requests. Antigravity gets no files, no terminal and no permissions. Antigravity saves each request as a conversation. ServeMate tries to delete it when the session closes. On Windows, locked files may remain until cleanup after an idle shutdown, sign-out or restart. It runs as the server's own agent, which leaves out Antigravity's default instructions, tools, skills and rules, and the cleanup instructions are added to that agent's. An `agy` without `--agent` keeps its own instructions. Its models are those Antigravity offers your account. `antigravity_model` and `antigravity_effort` work like Claude's.

The settings page can install Claude Code or Antigravity for you. ServeMate runs the maker's official installer on the server's computer (`irm https://claude.ai/install.ps1 | iex` on Windows, `curl -fsSL https://claude.ai/install.sh | bash` elsewhere, and the same at `antigravity.google/cli` for Antigravity).

**Local models.** On Windows and Linux, the first time a speech model loads, the server times it on the graphics card and the processor, and keeps the faster one. A graphics card that is clearly fast enough is kept without timing the processor.

## Other devices

By default only the same computer can connect. To add a device, the settings page shows a one-time **pairing code**, which works once, for two minutes. The app on the device proves it has the code and gets a **device key** of its own.

- A phone scans the code as a QR code, which holds a secret no one can guess, the server's addresses and its key fingerprint.
- A computer finds the server by name on the same network (mDNS, as `_talkmate._tcp`), and the user types the code's six digits. They are never sent, and they have one try: after a wrong one they no longer work, though the QR code still does (see [Adding a device](#adding-a-device)).

A device can do all the owner can with this computer's own models and settings. It cannot add or disconnect other devices, see the Server Key, or change a sign-in: a sign-in can only be started on the server's own computer. Disconnect a device on the settings page and its key stops working at once.

Every device uses the API models the owner chose, with the owner's API credits. While speech is set to an API provider, a device transcribes with `POST /v1/api/{id}/dictate`; while cleanup is, it cleans up through `POST /v1/text`, always with the owner's model. The keys stay in this computer's key store: the device sends audio and text, and never sees a key. Disconnecting a device stops it at once. Only the owner, on this computer, chooses or changes an API model, its settings or a key: a device that tries gets `owner_only`. A device sees only the API providers in use in its status. It can go back to the computer's own speech models with `{"cloud": {"speech": "local"}}`, but not to an API. Live API transcription stays on this computer.

The server answers the network only while a pairing code is live or a device is added. It switches by itself, with no restart. When it stops, the connections that other devices still hold are closed, after the reply on its way. If the network cannot be listened on, the server answers its own computer and tries the network again by itself. Windows asks once to let it through the firewall.

Other devices reach the server only over TLS (see [Encryption](#encryption)). The server's own computer reaches it in plain HTTP at `127.0.0.1`.

### Away from home, with Tailscale

[Tailscale](https://tailscale.com) connects your devices privately over the internet. Install it on the server's computer and on your device, with the same account. The device then reaches the server at the computer's Tailscale address (`100.x.y.z`), over the same TLS and with the same key, as at home. A pairing link lists that address with the others, so a device added at home finds the server away from it too.

## Set it up with an agent

The server is also an MCP server at `http://127.0.0.1:47800/mcp`. An agent on the same computer needs no key. One elsewhere reaches `https://<address>:47800/mcp`, pins the server's key (see [Encryption](#encryption)) and sends the Server Key as a bearer token. An agent can check what is ready, start a sign-in, download a model and add a device.

```sh
claude mcp add --transport http servemate http://127.0.0.1:47800/mcp
```

## Encryption

The server listens on one port. A connection from the server's own computer (a loopback address) is plain HTTP. Every other connection, over Wi-Fi, a cable or Tailscale, is TLS (1.2 or 1.3, `http/1.1`); one that sends plain HTTP is closed unanswered.

On its first start the server makes its own key (ECDSA P-256) and a self-signed certificate, and keeps them in its folder: `tls-key.pem`, which only your user can read, and `tls-certificate.pem`. No certificate authority vouches for them, so a client trusts no certificate authority either. It **pins the server's key**:

- The **fingerprint** is the SHA-256 of the certificate's SubjectPublicKeyInfo (its DER bytes, the whole `SEQUENCE`), written as 64 lowercase hex digits. It names the key, not the certificate: a new certificate for the same key keeps it.
- In every TLS handshake, the client takes the server's certificate, computes the fingerprint of its key and compares it with the one it pinned. It ignores the certificate's name, dates and issuer, and still checks the handshake's signature with that key. Any other key fails the handshake, before the client sends a request: a Server Key or device key never reaches a server that did not show the pinned key.
- The client keeps its connections open between requests (and may resume TLS sessions), so a dictation pays for no new handshake. It follows no redirect.

Another device has 5 seconds to finish its TLS handshake, and 10 seconds from connecting to send a request with a key that works (a device key or the Server Key, on any route). A connection that has not is closed; one that has is kept with no limit while that key works, so a long recording or a status stream is never cut off. When the owner disconnects a device, the connections its key opened are closed. Until then other devices hold 64 connections at most, and 8 from any one address; more are closed as they come. This computer's own connections are never counted. A client that keeps a connection open between requests sends its key with each one, `GET /v1/info` included.

Never forward the plain listener: anything that reaches `127.0.0.1` on the server's port, such as a proxy on the same computer passing on other devices' requests, is treated as the server's own computer.

A worked example. A key's SubjectPublicKeyInfo, in base64:

```
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEaxfR8uEsQkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpZP40Li/hp/m47n60p8D54WK84zV2sxXs7LtkBoN79R9Q==
```

Its 91 bytes hash to the fingerprint:

```
5cd252fb0ce8932436faf8ccd1040981b89ee4ad6b9fe9e2a2b7e71aacb27cd3
```

The same from a server's certificate file:

```sh
openssl x509 -in tls-certificate.pem -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256
```

How a client learns the fingerprint:

- **A phone** reads it from the pairing link (`fp`) and pins it from its first request.
- **A computer** learns it in the pairing exchange, which proves no one sat between (see [Adding a device](#adding-a-device)).
- **Your own program elsewhere**, with the Server Key, gets it on the server's computer: `servemate status` prints `Fingerprint: …`, and `GET /v1/connection` there gives `fingerprint`. It pins that, and reaches `https://<address>:<port>`.

## The interface

`GET /` is the settings page, for the server's own computer only (`this_computer_only` (403) elsewhere). Its fonts are at `GET /fonts/{name}`. Every other request carries a key as `Authorization: Bearer <key>`, except where the table says otherwise:

- **The owner** sends the Server Key, or nothing at all from the server's own computer when the request is addressed to it as `127.0.0.1` or `localhost`.
- **A device** sends its device key.

Errors are `{"error": {"problem", "message"}}`. `wrong_key` (401) is a missing or disconnected key, `owner_only` (403) is a device asking for what only the owner may do, and `this_computer_only` (403) is a sign-in change from another computer.

| Request                               | Who                                        | Body                                                                                                                                                                                                                                                                                                                        | Reply                                                                               |
| ------------------------------------- | ------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| `GET /v1/info`                        | Anyone                                     |                                                                                                                                                                                                                                                                                                                             | `{name, version, api, id, computer, system}`                                        |
| `GET /v1/status`                      | Owner, device                              |                                                                                                                                                                                                                                                                                                                             | The status                                                                          |
| `GET /v1/events`                      | Owner, device                              |                                                                                                                                                                                                                                                                                                                             | The status, again whenever it changes                                               |
| `PUT /v1/settings`                    | Owner, device                              | `{speech_model?, cleanup_provider?, cleanup_model?, writing_style?, dictation_languages?, auto_detect_language?, chatgpt_model?, claude_model?, antigravity_model?, claude_fast?, cloud?, claude_effort?, chatgpt_effort?, antigravity_effort?, instructions?, automatic_styling?, category_styles?, place?, answered_new_models?}` | The new status                                                                      |
| `POST /v1/places`                     | Owner, device                              | `{id, name, guess}`                                                                                                                                                                                                                                                                                                         | Notes an app or website dictated in                                                 |
| `POST /v1/models/{id}`                | Owner, device                              |                                                                                                                                                                                                                                                                                                                             | Starts a download                                                                   |
| `DELETE /v1/models/{id}`              | Owner, device                              |                                                                                                                                                                                                                                                                                                                             | Removes a model, or stops its download                                              |
| `POST /v1/warm`                       | Owner, device                              | `{provider, model?, prompt?, instructions?, result_instructions?, preconnect?, keep_warm?}`                                                                                                                                                                                                                                 | Gets a provider or a speech model ready                                             |
| `POST /v1/speech`                     | Owner, device                              | `{model, audio, language?, vocabulary?, token_times?}`                                                                                                                                                                                                                                                                      | The model's transcript                                                              |
| `POST /v1/text`                       | Owner, device                              | `{provider, instructions, input, model?}`                                                                                                                                                                                                                                                                                   | `{text}`                                                                            |
| `POST /v1/text/result`                | Owner, device                              | `{provider, instructions, input, model?}`: the same as `POST /v1/text`                                                                                                                                                                                                                                                      | `{result}`: the `result` form                                                       |
| `POST /v1/completions`                | Owner, device                              | `{model, prompt, max_tokens, stop?, draft?}`                                                                                                                                                                                                                                                                                | `{text, finish}`                                                                    |
| `POST /v1/text/check`                 | Owner, device                              |                                                                                                                                                                                                                                                                                                                             | Asks the providers again; the new status                                            |
| `POST /v1/text/chatgpt/sign-in`       | The server's computer                      |                                                                                                                                                                                                                                                                                                                             | `{url}` to open in a browser                                                        |
| `DELETE /v1/text/chatgpt/sign-in`     | The server's computer                      |                                                                                                                                                                                                                                                                                                                             | Signs out                                                                           |
| `POST /v1/text/{id}/install`          | The server's computer                      |                                                                                                                                                                                                                                                                                                                             | Starts the official installer (202)                                                 |
| `POST /v1/text/{id}/sign-in`          | The server's computer                      |                                                                                                                                                                                                                                                                                                                             | `{url}` to open in any browser, for `claude_code` or `antigravity`                  |
| `PUT /v1/text/{id}/sign-in`           | The server's computer                      | `{code}`: the code the page showed                                                                                                                                                                                                                                                                                          | Signs in                                                                            |
| `DELETE /v1/text/{id}/sign-in`        | The server's computer                      |                                                                                                                                                                                                                                                                                                                             | Signs out, for `claude_code` or `antigravity`                                       |
| `POST /v1/pairing-code`               | Owner                                      |                                                                                                                                                                                                                                                                                                                             | `{code, link, expires_in}`                                                          |
| `DELETE /v1/pairing-code`             | Owner                                      |                                                                                                                                                                                                                                                                                                                             | Cancels the code                                                                    |
| `POST /v1/devices`                    | Anyone with a link's secret                | `{code, name, kind, system?}`                                                                                                                                                                                                                                                                                               | `{id, key, server, computer}`                                                       |
| `POST /v1/pairing/start`              | Anyone, while a code is live               | `{spake}`                                                                                                                                                                                                                                                                                                                   | `{session, spake}`                                                                  |
| `POST /v1/pairing/finish`             | Anyone, while a code is live               | `{session, confirm, name, kind, system?}`                                                                                                                                                                                                                                                                                   | `{id, key, server, computer, confirm}`                                              |
| `DELETE /v1/devices/{id}`             | Owner, or that device                      |                                                                                                                                                                                                                                                                                                                             | Disconnects the device                                                              |
| `PUT /v1/devices/{id}`                | The server's computer                      | `{api_credits}`                                                                                                                                                                                                                                                                                                             | For older apps: `true` changes nothing, and `false` is refused                      |
| `POST /v1/api/{id}/dictate`           | The server's computer, device              | `{audio, smart?, realtime?, keywords?, languages?, instructions?, image?}`                                                                                                                                                                                                                  | `{text, usage?}`, from `openai_api` or `gemini_api`. `usage` holds Gemini or OpenAI Realtime token counts (`audio_input_tokens`, `image_input_tokens`, `cached_image_input_tokens`). A device may use only the owner's chosen provider and OpenAI speech model |
| `GET /v1/connection`                  | Owner                                      |                                                                                                                                                                                                                                                                                                                             | `{key, on_network, address, fingerprint, local}`                                    |
| `POST /v1/qr`                         | Owner                                      | `{text}`                                                                                                                                                                                                                                                                                                                    | `text` as a QR code, an SVG picture: the settings page shows a pairing link with it |
| `POST /v1/unload`                     | Owner                                      |                                                                                                                                                                                                                                                                                                                             | Lets go of every loaded model                                                       |
| `POST /v1/stop`                       | The server's computer, with the Server Key |                                                                                                                                                                                                                                                                                                                             | Stops the server after the reply                                                    |

### The status

For compatibility, version 2 keeps the original discovery service, pairing link scheme, handshake names and "TalkMate Server" identifier. Display ServeMate as the product name. `GET /v1/events` sends it as server-sent events named `status`: the whole status at once, then again whenever something changes, four times a second at most. A client keeps the last one and never has to ask. A device that is disconnected gets one last event named `disconnected`, and its stream ends.

```json
{
  "name": "TalkMate Server",
  "version": "0.1.0",
  "api": 2,
  "id": "9f2c41d07ab3e658",
  "computer": "Office PC",
  "system": "Windows",
  "models": [
    {
      "id": "fluid_speech_pro",
      "name": "Fluid Speech Pro",
      "kind": "speech",
      "family": "parakeet",
      "badge": "Best for most",
      "recommended": true,
      "more": false,
      "replaces": [],
      "meters": [
        { "label": "Speed", "value": 5 },
        { "label": "Languages", "value": "25" }
      ],
      "bytes": 741819456,
      "vocabulary": true,
      "language": false,
      "languages": ["en", "de"],
      "writing_style": false,
      "installed": true,
      "downloading": 0.42,
      "preparing": false,
      "retires": "2027-03-01",
      "new": false
    }
  ],
  "plan": { "name": "Your AI plan", "badge": "No download", "meters": [] },
  "text": [
    {
      "id": "chatgpt",
      "name": "ChatGPT",
      "kind": "chat",
      "ready": false,
      "problem": "not_signed_in",
      "action": "sign_in",
      "writing_style": true,
      "models": [],
      "default_model": "example-model"
    }
  ],
  "speech": "fluid_speech_pro",
  "cleanup": {
    "provider": "local",
    "kind": "completion",
    "model": "s1_mini",
    "ready": true,
    "writing_style": true
  },
  "writing_style": "semi_formal",
  "automatic_styling": true,
  "category_styles": {
    "email": null,
    "work_chat": "semi_casual",
    "personal_chat": null
  },
  "places": [
    { "id": "app:slack.exe", "name": "Slack", "guess": "work_chat" },
    {
      "id": "site:mail.google.com",
      "name": "mail.google.com",
      "guess": "email",
      "chosen": "personal_chat"
    }
  ],
  "dictation_languages": ["en", "de"],
  "auto_detect_language": false,
  "devices": [
    {
      "id": "QhyBynGld72i",
      "name": "Test phone",
      "kind": "phone",
      "system": "iPhone",
      "created": 1796036400,
      "active": 1796040000
    }
  ],
  "pairing": false,
  "pairing_digits": false,
  "working": false,
  "on_network": true,
  "addresses": ["192.168.1.20", "100.101.102.103"]
}
```

- `models` is the catalogue (`src/catalogue.json`), in the order to list it, with each model's card. A meter's `value` is a number (dots out of five), a text (shown as it is) or true or false (yes or no). `more` puts a model under "more models". `replaces` lists older model IDs. A client can include replacements alongside its own shortlist. `retires` is there only for a deprecated model: its retirement date as `YYYY-MM-DD`. Apps decide how to handle it. `new` marks a model added in the last 30 days. `downloading` is there only during a download, from 0 to 1. `family` is the kind of model it is (`parakeet`, `qwen3_asr`, `cohere_v2` or `llama`), which tells a client how to use it.
- `text` is the text providers. Those of `kind` `chat` are the rows of the `plan` card. `action` is the one thing to do next: `use`, `sign_in`, `install` (`POST /v1/text/{id}/install`; `install` has the official `command`, and whether it is `installing` or `failed`) or `check_again` (`POST /v1/text/check`). The provider in use has none. A model with `fast` offers Fast: API models as the model list says, and Claude Code's and Codex's as each reports them. Fast is on for every model that offers it until normal speed is chosen for that model: `PUT /v1/settings` with `{"cloud": {"provider": id, "model": id, "fast": false}}`, or `{"claude_fast": false}` for the Claude Code model in use. The provider's `fast` says it is set, and `fast_allowed` that the account may use it (`fast_refused` when the provider said no to it). `effort` is how hard the provider's model is set to think. The chat providers can be missing from the very first status after the server starts, while they are asked. `result` says the provider can fill in the `result` form (`POST /v1/text/result`); an older server never sends it.
- `new_models` are newer models offered for the speech and the cleanup model in use: a model whose `replaces` in the catalogue names one of them. A client can ask whether to download them and send `answered_new_models` in `PUT /v1/settings` with the answer, either way, so it is not asked again.
- `speech`, `cleanup` and `writing_style` are what is in use. `PUT /v1/settings` changes them: an absent field stays, and an empty one goes back to nothing chosen. A `cleanup_model` stays while its `cleanup_provider` does; another provider starts with its own default. `writing_style` is a name the client chose, which the server only keeps. Removing a model that is in use clears that choice.
- `automatic_styling` says whether the style follows where the user dictates (on unless turned off). There are four categories: `email`, `work_chat`, `personal_chat` and `everything_else`. `category_styles` holds the style of the first three, null for the app's default; Everything else's is `writing_style`. Dictation apps decide which category a dictation is in, and which style that is; the server only keeps the choices. A style name is `semi_casual` (very casual), `semi_formal` (Casual) or `formal` (Formal.); an old `casual` reads as `semi_casual`.
- `places` are the apps and websites dictated in since the server started, then the others the owner chose a category for. A device sends each with `POST /v1/places` when a dictation starts: `id` is `app:` and the app's identifier, or `site:` and a website's host name only (never a full address); `guess` is the app's guess of the category. `chosen` is the owner's choice, set with `place: {id, category}` in `PUT /v1/settings`; a null `category` goes back to the guess. Only choices are saved.
- `dictation_languages` are the languages the user dictates in, as ISO codes in the order picked (English unless chosen), and `auto_detect_language` says the speech model finds the language itself instead. The server only keeps them for its clients: they stay across speech models, and a speech request still names its own `language`. `PUT /v1/settings` takes at least one code (`bad_request` otherwise).
- `devices` have times in seconds since 1970. `active` is exact to the minute. `api_credits` is always true: older apps read it to know that a device may use the owner's API models.
- `pairing` says a pairing code can add a device; `pairing_digits` that its six digits still can (see [Adding a device](#adding-a-device)).
- `working` says a model import or a provider sign-in runs, which stopping the server would cut off. Downloads, installs and requests are not counted. An older server never sends it.
- `instructions` are the owner's own cleanup instructions (`base`, and one per writing style), and `own_instructions` are the defaults: the built-in words (`src/text/chat_instructions.json`), or newer ones from the signed catalogue's `chat_instructions`. `chat_instructions` holds the same defaults with their `format` and `updated` day, for an app that takes them when they are newer than its own. Dictation apps send their instructions with each `POST /v1/text`; the server puts the owner's words in place of the parts it knows. Only the owner changes them, all at once: a part that is absent or empty goes back to the default.
- `addresses` are where another device may reach the server's computer, the likeliest first. A device keeps them, to find the server again on another network (Tailscale).

### Models

`POST /v1/text` asks a chat provider (ChatGPT, Claude Code, Antigravity). `POST /v1/completions` gives a prompt to a text model on the computer, which writes what follows it. A `draft` gives the model text the reply will mostly copy.

To reduce the wait for a local completion, send the known start of the prompt to `POST /v1/warm`. As more words settle during dictation, send the longer prefix in `prompt`. Always send the complete final prompt to `POST /v1/completions`. The model can reuse the matching part. Reading the prompt in different batches can change the exact wording or punctuation.

`POST /v1/text/result` asks a chat provider to fill in the `result` form instead of writing text: `{"result": {"status", "text", "reason"}}`, where `status` is `write`, `answer` or `cannot_apply`. It takes the same request as `POST /v1/text`, and the caller's instructions say what each status means. Only a provider whose status says `result` takes it: ChatGPT, Codex, Claude Code 2.1.205 or later, and the API providers. Each gets the form its own way, as a tool or function it must call once or as a reply held to a schema, and gives the model no other tool. A reply that is not exactly one form of the right shape fails, and the server never asks again. Antigravity cannot fill it in: its agent has no tools, and gets none.

For chat cleanup, call `POST /v1/warm` when recording starts. Claude Code and Antigravity can prepare a single-use session with the same `model` and `instructions` you will send to `POST /v1/text`. Instructions can include personal vocabulary. Send the transcript and surrounding document only in the final `input`. Codex can start and check its account and model ahead of time. ChatGPT can refresh its connection and sign-in. Preparation is optional. Each request still gets its own conversation.

With an API provider selected and configured, set `preconnect` to `true` at the start of recording or writing. The server can open a connection with a HEAD request to the provider’s models endpoint. It sends no key or user input and skips repeated checks within 30 seconds.

For a Claude Code form, send the fixed instructions in `result_instructions` instead of `instructions`. Older servers ignore this field. Keep the request and any personal context in the final `input`. The form has a separate waiting process, so preparing it leaves dictation ready.

Claude Code 2.1.347 (plain text) and 2.1.353 (plain text and forms) handle a single space locally. ServeMate uses it to finish startup and checks that the reply reports zero model turns and zero token use before sending input. If that check fails or times out, ServeMate starts a fresh process. Other versions use the normal startup path without the space.

`POST /v1/warm` with the provider `speech` loads a speech model ahead of its first use: `model`, or the one in use. The status shows it as `preparing` meanwhile. With `keep_warm` it loads nothing: it keeps a loaded model quick to answer while its user still speaks. A client sends that a few times a second during a recording on Windows and Linux, where a graphics card slows down when left idle, and once at the start of a recording on a Mac.

When its sender drops a speech or completion request, the server stops working on it at the model's next stopping point, so the next request waits less. A text model stops at its next token. A speech model stops between its own steps, which for Qwen3-ASR and Rumble 2 Flash means a window that has started is finished.

`audio` is mono 16 kHz audio as 16-bit little-endian samples, in base64.

### Model updates

Standalone ServeMate checks [its model list](https://gettalkmate.com/models/servemate.json) at startup and once a minute. It checks the signature in `servemate.json.sig` and accepts only a higher version. If the files are missing, changed or unreachable, it keeps the last verified list or uses its built-in list on a first run. No GitHub account is needed.

A new model appears in the list. ServeMate never asks the user to upgrade, starts a download on its own or changes a selection when a model retires. Keep existing model IDs and downloads available. Each client can use `replaces`, `successor` and `new_models` to decide which upgrades to suggest or require.

ChatGPT models come from the signed-in account. While a client watches for changes, ServeMate checks about once a minute. Antigravity reports models when a session opens. Claude Code reports its own models, named and ordered by the signed model list, with a built-in fallback. API key models come from the same list. A new model family that requires a different runtime still needs a new build.

An app that starts `servemate serve --app-managed` supplies its own `SERVEMATE_APP_CATALOGUE_URL` and `SERVEMATE_APP_CATALOGUE_KEY` at build time. Without both, it stays on its built-in list. TalkMate checks its own feed every six hours. Online updates add models and leave the built-in choices alone. A TalkMate release can remove a model and move its users.

### Publish the standalone list

1. Edit `src/catalogue.json`. For Claude Code and API key models, also edit `src/text/model_manifest.json` and advance its `updated` date. For the cleanup instructions, edit `src/text/chat_instructions.json` and advance its `updated` date. Raise the catalogue version for any of these changes.
2. Run `cargo test --locked` and `scripts/publish-models.sh --check`. The check signs and verifies a local copy. It needs Bash, Python 3 and minisign.
3. After review and merge, run `scripts/publish-models.sh` from a clean main with Bun and Wrangler access to the release bucket. Set `CLOUDFLARE_ACCOUNT_ID` and `SERVEMATE_RELEASE_BUCKET` in the publishing environment. The script checks the live version and uploads the signature first. The website serves only the two public files for this feed.

The Ed25519 minisign pair lives outside the checkout in `~/.servemate/catalogue.key` and `~/.servemate/catalogue.pub`. Override the paths with `SERVEMATE_CATALOGUE_KEY` and `SERVEMATE_CATALOGUE_PUB`. Restrict access to the signing account. Keep an encrypted backup on another device. Never put the private key in source control, logs or releases.

To rotate the key, generate a fresh pair in a separate secure directory with `minisign -G -E -p catalogue.pub -s catalogue.key` (omit `-E` on minisign 0.x). Back it up. Set `OWN_PUBLIC_KEY` in `src/catalogue_updates.rs` to the output of `python3 -c "import base64; print(base64.b64encode(open('catalogue.pub','rb').read()).decode())"`. Release the new build before signing the next list with the replacement pair. Old builds keep their last verified list until upgraded. If a key was compromised, stop publishing and distribute a build with the replacement key immediately.

### Adding a device

The owner's computer asks for a code: `POST /v1/pairing-code` gives `{"code": "482913", "link": "talkmate://pair?…", "expires_in": 120}`. It shows `code` as digits and `link` as a QR code. A new code replaces the one before. A code adds one device, within its two minutes. The six digits and the link's secret are two ways to the same code: a phone uses the secret, a computer the digits. A device added either way ends both. The digits have one try: when it fails, they no longer work, and the secret goes on until the code runs out or is cancelled. `wrong_code` (403) is a code that is wrong, used, cancelled or too old.

**The pairing link** (interface version 2) is `talkmate://pair?` with these query fields, URL-encoded:

| Field  | Value                                                                                                    |
| ------ | -------------------------------------------------------------------------------------------------------- |
| `v`    | `2`                                                                                                      |
| `code` | The code's secret: 128 random bits, as 22 characters of URL-safe base64 without padding. Not the digits. |
| `fp`   | The server's key fingerprint: 64 lowercase hex digits                                                    |
| `port` | The port the server listens on                                                                           |
| `id`   | The server's id                                                                                          |
| `name` | The computer's name                                                                                      |
| `host` | An address the server may be reached at, the likeliest first; repeated, up to six (Tailscale's included) |

For example: `talkmate://pair?v=2&code=q8Zr1mT0bV3xW6yE2nA9cQ&fp=5cd252fb…7cd3&port=47800&id=9f2c41d07ab3e658&name=Office+PC&host=192.168.1.20&host=100.101.102.103`.

**A phone** pins `fp` and sends `POST /v1/devices` to `https://<host>:<port>` with the link's `code` as it is: `{"code": "q8Zr1mT0bV3xW6yE2nA9cQ", "name": "Test phone", "kind": "phone", "system": "iPhone"}`. It gets `{"id", "key", "server", "computer"}` and keeps `key`, which is shown this once. It checks that `server` is the link's `id`. `POST /v1/devices` takes only the link's secret: the six digits are refused there. A wrong secret is refused with `wrong_code` and leaves the code as it was.

**A computer** has only the six digits a person typed, and found the server through mDNS, which anyone on the network can answer. It never sends the code. It runs SPAKE2 with the server, then both sides confirm the server key each saw in its TLS handshake, so a machine in the middle can neither learn the code nor get a key:

1. The computer opens TLS to the server without a pin, and notes the fingerprint `F` of the key the server showed. Every later connection of the exchange must show the same key.
2. SPAKE2 on the Ed25519 group (as the RustCrypto `spake2` crate, version 0.4, makes it), asymmetric: the computer is side A, the server side B. The password is the six digits as ASCII. The identities are `talkmate client` (A) and `talkmate server` (B), as ASCII. Each message is 33 bytes; the shared key `K` is 32 bytes.
3. `POST /v1/pairing/start` with `{"spake": <A's message>}` gives `{"session", "spake": <B's message>}`. Nothing in it depends on the code being right. This exchange is the digits' one try: while it is under way, another start gets `busy` (409), and if it is not finished within 10 seconds the digits are used up.
4. The computer derives `K` and sends `POST /v1/pairing/finish` with `{"session", "confirm", "name", "kind": "computer", "system"}`, where `confirm` = HMAC-SHA256 with key `K` of the ASCII bytes `talkmate client confirms` followed by the 32 bytes of `F`.
5. A `session` that is not the exchange under way gets `unknown_session` (409) and changes nothing. For that session, the server checks `confirm` against its own fingerprint. If anything is wrong (the code, the key the computer saw, as when someone relays between them, a `confirm` that is not base64, or an empty `name`), the digits are used up and an error comes back: `wrong_code` (403), or `bad_request` (400) for what cannot be read. Otherwise the computer is added, and the reply is `{"id", "key", "server", "computer", "confirm"}`, where `confirm` = HMAC-SHA256 with `K` of `talkmate server confirms` followed by the server's fingerprint.
6. The computer keeps `key` only when that `confirm` matches its own `F`. It pins `F` from then on, at any address and port.

Bytes in these bodies (`spake`, `confirm`) are standard base64 with padding. A worked example of a confirmation: with `K` = 32 bytes of `0x01` and `F` = 32 bytes of `0x02`, the computer's `confirm` is `cf75f7f79c9e5c55c81fc069d40b6dc4138bab36b2c4f4c8460d86cf2a470cab` (hex, before base64).

`id` in `GET /v1/info`, in the link and in the mDNS entry stays the same for a server, so a device knows its server again at another address. What is trusted there is the pinned key: a device checks `id` too, but only after the handshake showed that key.

## Started by another program

A program that runs the server as its helper starts it with `servemate serve --stop-with-parent --port 0` and keeps the server's standard input open. Port `0` is any free port. Once the server listens, it writes one line to standard output and nothing else, never the Server Key:

```
port=47800
```

The server stops when that program ends.

One server runs per folder: a second one exits with code 3. A running server notes where it listens in `running.json` in its folder (its port, its process and its binary), which never holds the Server Key. `servemate stop` stops the server that runs for the folder, as `POST /v1/stop` does from the server's own computer with the Server Key (another account on the computer cannot stop it). `--home` names the folder.

## Where it keeps things

| System | Default data folder |
| --- | --- |
| Windows | `%APPDATA%\servemate` |
| macOS | `~/Library/Application Support/servemate` |
| Linux | `$XDG_CONFIG_HOME/servemate` or `~/.config/servemate` |

Treat this folder as private. It contains the Server Key and settings in `config.json`, app preferences in `apps.json`, paired devices in `devices.json`, sign-in data, TLS keys and the `models/` downloads. ServeMate stores API keys in the operating system’s credential store.

Local models process audio and text on the server computer. ServeMate contacts the catalogue service to check for updates and the model host when you request a download. When you use an online provider, it receives the request and its data policies apply. See [Providers](#providers) for sign-in and conversation storage details.

Set `SERVEMATE_HOME` to use another folder. The `--home` option takes precedence over both the environment and the default.

Use `SERVEMATE_CLAUDE_PROGRAM` or `SERVEMATE_ANTIGRAVITY_PROGRAM` to select a specific installation of a provider's command line tool.

### Upgrading from ServerMate

ServeMate was called ServerMate. An upgrade keeps everything:

- On the first start with the default location, ServeMate moves the `servermate` folder (or the older `talkmate-server` folder) to `servemate`, if the new folder does not exist. Settings, the Server Key, sign-ins, added devices, the TLS key and downloaded models move with it. Stop the old server first: a folder in use moves at a later start.
- Environment variables of the old name still work: `SERVERMATE_HOME` where `SERVEMATE_HOME` is not set, and the same for the others. If you used `TALKMATE_SERVER_HOME`, set `SERVEMATE_HOME` to that same path.
- The commands and options are the same. Keep the `servermate` launcher beside `servemate` for older scripts.
- Paired devices and apps keep working without pairing again. The protocol names stay as they were (see [The status](#the-status)).
- On Windows, the firewall may ask once to let the renamed program through.
