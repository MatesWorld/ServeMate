# Apps on the settings page

Each app that uses ServeMate gets its own section on the settings page. The
app says what the section holds. ServeMate draws it.

```
 App                      ServeMate                      Settings page
  |  PUT /v1/apps/{id}        |                               |
  |  {name, controls}  ---->  |  checks it, saves apps.json   |
  |                           |  ------------ status -------> |  one section per app
  |                           |  <------- owner changes ----- |
  |  GET /v1/apps/{id}  ----> |                               |
  |  <---- values ----------  |                               |
```

The section is data only: a name and a list of controls. An app sends no
script and no HTML. The page draws each control with its own parts and shows
the app's words as plain text.

All apps share one pool of models: the models on the computer and the
owner's AI plans. The page's **AI models** group downloads models and signs
in to plans. Each app's section only picks from that pool.

## Add or update an app

```http
PUT /v1/apps/{id}
Authorization: Bearer <Server Key or device key>
Content-Type: application/json

{
  "name": "TalkMate",
  "controls": [
    { "kind": "speech", "label": "Speech model" },
    { "kind": "cleanup", "label": "Cleanup model" },
    { "kind": "dictation", "label": "Dictation settings" }
  ]
}
```

Send it each time the app connects. Sending the same again changes nothing.
The reply is the app (see [Read an app](#read-an-app)).

`{id}` is 1 to 40 characters: lower-case letters, digits, `-` and `_`,
starting with a letter or a digit. Pick one id per app and keep it.

When an app sends new controls, values chosen before stay where their
control still takes them. A value whose control is gone, or no longer
takes it, goes back to the default.

A request from the server's own computer needs no key. Any other needs the
Server Key or a device key (see [Other devices](reference.md#other-devices)).

## Controls

Every control has a `kind` and a `label`: 1 to 60 characters, shown as the
row's title.

### Bound controls

These show settings the server keeps for every app. They change what
`PUT /v1/settings` changes, so an app reads them in `GET /v1/status`. They
keep no value of their own and have no `key`. An app shows each one at most
once.

| `kind`      | What it shows                                                                                                      | Read it in `/v1/status`                                         |
| ----------- | ------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------- |
| `speech`    | The speech model                                                                                                   | `speech`                                                        |
| `cleanup`   | What cleans up a dictation: a model on the computer, a plan, or Off. With a plan: its model, effort and speed      | `cleanup`                                                       |
| `dictation` | The dictation languages, the writing style, the cleanup instructions, and Automatic styling, where each one applies | `dictation_languages`, `writing_style`, `instructions`, and more |

Two apps that both show `speech` show the same setting: changing it in one
section changes it in the other.

### Own controls

These keep a value per app, under their `key`: 1 to 40 lower-case letters,
digits and `_`, different for each control of the app.

| `kind`   | Value                           | Other fields                                                                                    |
| -------- | ------------------------------- | ----------------------------------------------------------------------------------------------- |
| `toggle` | `true` or `false`               | `default`: `false` if not given                                                                 |
| `text`   | A string                        | `default` (`""`), `placeholder` (up to 120 characters), `max_length` (1 to 4000; 500 if not given) |
| `select` | One of the options' `value`     | `options`: 1 to 32 of `{ "value", "label" }`. `default`: the first option if not given          |
| `model`  | A model id, or `null` for none  | `models`: `"speech"` or `"text"`, the kind of model it picks                                    |

A `model` control picks from the models the server offers of that kind. When
the owner picks one that is not downloaded yet, the page downloads it. A
model an app's control holds is in use: the page does not delete it.

Example, an app with its own settings:

```json
{
  "name": "Notes",
  "controls": [
    { "kind": "speech", "label": "Speech model" },
    { "kind": "toggle", "key": "summaries", "label": "Write a summary", "default": true },
    {
      "kind": "select",
      "key": "tone",
      "label": "Summary tone",
      "options": [
        { "value": "plain", "label": "Plain" },
        { "value": "warm", "label": "Warm" }
      ]
    },
    { "kind": "text", "key": "signature", "label": "Signature", "placeholder": "— Sent from Notes", "max_length": 80 },
    { "kind": "model", "key": "summary_model", "label": "Summary model", "models": "text" }
  ]
}
```

## Read an app

```http
GET /v1/apps/{id}
```

```json
{
  "id": "notes",
  "name": "Notes",
  "controls": [
    { "kind": "speech", "label": "Speech model" },
    { "kind": "toggle", "key": "summaries", "label": "Write a summary", "default": true },
    {
      "kind": "select",
      "key": "tone",
      "label": "Summary tone",
      "options": [
        { "value": "plain", "label": "Plain" },
        { "value": "warm", "label": "Warm" }
      ]
    },
    { "kind": "text", "key": "signature", "label": "Signature", "default": "", "placeholder": "— Sent from Notes", "max_length": 80 },
    { "kind": "model", "key": "summary_model", "label": "Summary model", "models": "text" }
  ],
  "values": {
    "summaries": true,
    "tone": "plain",
    "signature": "",
    "summary_model": null
  }
}
```

`values` holds every own control's value: the one chosen, or its default.
Bound controls are not in it.

`GET /v1/apps` lists every app, in the order they were added. The status
(`GET /v1/status`, and each `status` event of `GET /v1/events`) has the same
list as `apps`, so an app that follows the events sees a change at once.

## Change values

```http
PUT /v1/apps/{id}/values
Content-Type: application/json

{ "tone": "warm", "signature": null }
```

Each key gets its new value. `null` puts it back to its default. Every value
must fit its control, or nothing changes. The reply is the app.

## Remove an app

```http
DELETE /v1/apps/{id}
```

Removes the app and its values. Only the owner may: the server's own
computer or the Server Key. A device gets `403`. The app comes back, with
its defaults, the next time it sends `PUT /v1/apps/{id}`.

## Limits and errors

- At most 16 apps, 24 controls per app, 32 options per select.
- A request body is at most 64 KiB (`413` past that).
- Text a person reads holds no control characters.
- A field the server does not know is refused.

A refusal has the server's usual shape:

```json
{ "error": { "problem": "bad_request", "message": "the key tone is used twice" } }
```

| Status | `problem`       | When                                   |
| ------ | --------------- | -------------------------------------- |
| 400    | `bad_request`   | The declaration or a value is not valid |
| 401    | `wrong_key`     | No key, or a wrong one                 |
| 403    | `owner_only`    | A device tried to remove an app        |
| 404    | `unknown_app`   | No app has that id                     |
| 409    | `too_many_apps` | The server keeps 16 apps already       |

## Try it

On the server's own computer, no key is needed:

```sh
curl -X PUT http://127.0.0.1:47800/v1/apps/notes \
  -H 'Content-Type: application/json' \
  -d '{"name":"Notes","controls":[{"kind":"toggle","key":"summaries","label":"Write a summary"}]}'

curl -X PUT http://127.0.0.1:47800/v1/apps/notes/values \
  -H 'Content-Type: application/json' \
  -d '{"summaries":true}'

curl http://127.0.0.1:47800/v1/apps/notes
```

Open `http://127.0.0.1:47800`: Notes has its own section.
