# Writing a plugin

Protocol version 1.

A plugin is a program that shotline starts and talks to over stdin/stdout. It can be written in any
language. shotline handles everything around it: building prompts, quoting and asking before
spending, budgets, the ledger, where files go. The plugin only turns requests into API calls (or
local work) and reports back.

## Installing

Either put an executable called `shotline-plugin-<name>` on PATH, or make a folder
`~/.config/shotline/plugins/<name>/` (or `$SHOTLINE_HOME/plugins/<name>/`) with a
`shotline-plugin.toml`:

```toml
name = "venice"
exec = "venice.py"          # relative to this folder, or absolute
args = []                   # optional
protocol = 1
```

A folder wins over PATH when both have the same name, and an earlier PATH entry over a later one.
`shotline plugin ls` shows what was found, and the copies that weren't used, and
`shotline plugin doctor <name>` checks it. `shotline plugin pin <name> [path]` writes a folder whose
manifest points at that program (or the one in use), so it's used whatever PATH says;
`shotline plugin unpin <name>` takes it away. So does the plugin's page in the app's Preferences.

## Wire format

JSON-RPC 2.0, one JSON object per line, UTF-8. shotline writes requests to the plugin's stdin and
reads responses from its stdout, one request at a time. Anything the plugin wants to log goes to
stderr; shotline keeps the last lines and shows them if the plugin crashes.

```
→ {"jsonrpc":"2.0","id":1,"method":"describe","params":{}}
← {"jsonrpc":"2.0","id":1,"result":{"name":"venice","version":"0.1.0","protocol":1,...}}
```

The plugin should exit when stdin closes. shotline may start it once for a whole session or once
per call, so don't rely on either.

Timeouts on the shotline side: 5 minutes for `run`, 10 for `fetch`, 1 for everything else. A plugin
that doesn't answer in time is killed and restarted, so long work belongs behind `run` + `poll`.

## Environment

The plugin gets a clean environment: PATH, HOME, USERPROFILE, SYSTEMROOT, TEMP, TMP, TMPDIR, LANG
and LC_ALL if set, plus the variables it lists in `describe.env`. Values come from shotline's own
environment or from `~/.config/shotline/.env`. Nothing else leaks through, so ask for every key you
need.

`describe` is called with no keys at all and must work without them.

Settings that aren't secret and aren't needed, like a base URL or a list of models, go in
`describe.optional_env` instead. They're passed when set, and `describe` is asked again with them,
so they can change which models the plugin offers. Preferences shows them as plain text fields.

## Methods

### describe

No params. Returns:

```json
{
  "name": "venice",
  "version": "0.1.0",
  "protocol": 1,
  "env": ["VENICE_API_KEY"],
  "models": [
    {
      "id": "minimax-h3-max-reference-to-video",
      "op": "video.generate",
      "ref_image": "<Picture {n}>",
      "max_images": 30,
      "min_duration": 5,
      "max_duration": 15,
      "whole_seconds": true,
      "resolutions": ["480P", "768P", "1080P"],
      "aspects": ["16:9", "9:16"],
      "start_frame": true,
      "start_frame_with_refs": false,
      "audio_input": true
    }
  ]
}
```

`"editor": true` marks a plugin that answers `sequences` (and `open` if it can); leave it out
otherwise. `"app"` names the editor for people, as in "Open in FilmCraft".

Model fields other than `id` and `op` are optional; leave out what doesn't apply.

- `ref_image`: how a reference image is named in the prompt, `{n}` counting from 1. Without it
  shotline assumes the model takes no reference images.
- `max_images`, `max_audio`: reference limits.
- `min_duration`, `max_duration` in seconds; `whole_seconds` if fractions aren't allowed.
- `resolutions`, `aspects`: allowed values, as the API spells them.
- `start_frame`, `start_frame_with_refs`, `audio_input`: what the model accepts.
- `end_frame`: it takes a frame to end on too (`end_frame` in the request), so it can make a
  bridge between two clips.
- `audio_mix`: the model plays the audio as the soundtrack and takes one clip, so shotline mixes
  the shot's lines into one track at their times first. Without it each line goes as its own
  clip, and a shot can't have more lines than `max_audio`.
- `frame_as_reference`: where the start frame can't go, shotline may send it as the first
  reference picture and ask in the prompt to open on it.
- `notes`: name of a prompt template (`prompts/models/<notes>.md`) with per-model tweaks.
- `params_schema`: JSON Schema (an object with `properties`) for the options the model takes in
  `params`. The app's Preferences shows a tick box for a boolean, a list for an `enum`, and a box
  to type in for anything else, using `title`, `description` and `default`. Leave out what shotline fills in
  itself, and options that change the price, since the quote wouldn't know. Mark a boolean that
  turns the provider's content filter on with `"x-safety": true`; the app shows it as the model's
  safe mode switch, settable for every film in Preferences and for one film in Film settings.
- `voice_schema`: for `audio.tts`, JSON Schema for the voice `settings` (an object with
  `properties`). The app shows a slider for a number with `minimum` and `maximum`, a list for an
  `enum`, a checkbox for a boolean and a text box for the rest, with `default` and `description`
  shown until the user sets one.
- `price`: how the model is charged, in a line, e.g. `$0.05 a second at 480P, x1.6 at 768P`.
  Shown when picking a film's default models. A guide only; `quote` gives the real price.

Operations:

```
image.generate     prompt (+ references) -> image
image.edit         inputs.image + prompt -> image
video.generate     prompt + references / start_frame / end_frame / audio refs -> video
video.lipsync      inputs.video + inputs.audio -> video
video.upscale      inputs.video -> video
video.interpolate  inputs.video -> video
audio.tts          prompt (the text) + voice -> audio
audio.music        prompt -> audio
audio.sfx          prompt -> audio
audio.transcribe   inputs.audio -> data (text with timings)
text.generate      prompt -> data (out.txt, the text)
text.chat          messages + tools -> data (reply.json, the model's next message)
x.<name>           anything else
```

### quote

Params: a request (below). Returns the price:

```json
{"amount": 0.40, "unit": "USD", "units": 8, "unit_name": "s"}
```

`unit` is a currency code or the provider's own credit name (`venice-credit`); shotline converts
with the rates the user sets. `units`/`unit_name` say what was counted and are optional.

quote must never cost anything. `shotline plugin doctor` calls it. If the API has no price
endpoint, work it out locally.

### run

Params: a request plus `output_dir`, an absolute folder the outputs go into. Returns
`{"job": "<your id>"}`. Start the work and return quickly.

### poll

Params: `{"job": "<id>"}`. Returns:

```json
{"state": "running", "progress": 0.4}
{"state": "done", "cost": {"amount": 0.40, "unit": "USD"}}
{"state": "failed", "error": {"kind": "content_policy", "message": "..."}, "cost": {"amount": 0.40, "unit": "USD"}}
```

`state` is one of `queued`, `running`, `done`, `failed`, `cancelled`. Include `cost` when you know
what was actually charged, including for failed jobs that still cost money. Without it shotline
books the quoted amount.

### fetch

Params: `{"job": "<id>", "output_dir": "<folder>"}`. Write the results into `output_dir` and return:

```json
{"outputs": [{"file": "out.mp4", "kind": "video"}], "data": null}
```

`file` is a name inside `output_dir`. `kind` is `image`, `audio`, `video` or `data`. `data` is any
JSON the job produced, e.g. a transcript. Only write inside `output_dir`.

### cancel

Params: `{"job": "<id>"}`. Returns `{}` when the provider will stop it. If it won't, because
it has started already or can't cancel at all, return an error saying so: shotline then tells the
user the job runs to the end and is charged, and keeps polling it as usual.

### rates (optional)

What one of your credit units costs:

```json
{"rates": [{"unit": "venice-credit", "amount": 0.004, "currency": "USD"}]}
```

User settings override this.

### balance (optional)

What's left on the account, one line per currency or kind of credit. It must be free to call:
shotline reads it before and after each job to see how much the job really took.

```json
{"balances": [{"amount": 3.82, "unit": "USD"}, {"amount": 0, "unit": "venice-diem"}]}
```

### voices (optional)

The voices `audio.tts` can use on the account. It must be free to call. `shotline plugin voices`
and the app's voice picker show them.

```json
{"voices": [{"id": "21m00Tcm4TlvDq8ikWAM", "name": "Rachel", "description": "american, calm",
  "preview": "https://.../rachel.mp3"}]}
```

`description` and `preview` (a URL to a short recording) are optional.

### usage (optional)

Params: `{"since": "2026-10-01T00:00:00Z"}`. What the provider actually charged, for
`shotline cost reconcile`:

```json
{"charges": [{"job": "abc", "time": "2026-10-30T10:12:03Z", "amount": 0.40, "unit": "USD"}]}
```

### sequences (optional)

For a plugin that links shotline to a video editor; it says `"editor": true` in `describe` and
may list no models. Params: `{"film": "/path/to/film"}`. Returns the editor's projects for that
film, read only, for the Cut page. It must be free to call.

```json
{"edits": [{"file": "/path/to/film/shared/edit.fcproj", "name": "Rain edit", "app": "FilmCraft",
  "sequences": [
  {"name": "Main edit", "width": 720, "height": 1280, "fps": 23.976,
   "video": [{"name": "Video 1", "enabled": true, "clips": [
     {"id": "29", "name": "01-010#1", "file": "/path/to/film/jobs/01K.../out.mp4", "start": 0,
      "length": 2, "from": 0.5, "speed": 1, "enabled": true}]}],
   "audio": []}]}]}
```

A track may also list `transitions`, each `{"id", "name", "from", "to", "start", "length"}` with
`from` and `to` the ids of the clips it joins, so the Cut page can show them.

Times are seconds. `video` starts at V1, `audio` at A1. A clip that isn't a file (a title, a
nested sequence) has no `file`; one in a take's job folder shows as that take. A project that
can't be read comes back with an `error` and no sequences, so the others still show. shotline
asks again when the film is read again or a file in `shared/` (or a project's own file)
changes. `app` names the editor for people, as in the Cut page's "Open in FilmCraft". `id` is the
editor's own name for a clip, for `edit`; leave it out if the editor can't be told to change one.
A clip's `luts` lists the LUTs the editor puts on it, in order: .cube files, or the editor's own
name for a built-in one (the preview leaves those out). A
`warnings` list next to `edits` (strings) shows on the Cut page as is, for problems on the
editor's side the user has to fix, like a filmcraft-cli that doesn't match the app's version.
When the plugin can put one right itself, `fixes` offers it as a button under the warning:

```json
"fixes": [{"warning": 0, "id": "update-cli", "label": "Update filmcraft-cli to 0.19.0"}]
```

`warning` is the warning's place in the list.

### fix (optional)

For an editor plugin: makes a fix `sequences` offered. Params `{"film": "...", "id": "update-cli"}`.
Returns `{"said": "filmcraft-cli is now 0.19.0"}`, shown under the warning; shotline then asks
`sequences` again. It may download things but never spends.

### open (optional)

For an editor plugin: opens the film's project in the editor so the cut can be changed there,
or makes one when there's none yet. Params:

```json
{"film": "/path/to/film", "file": "/path/to/film/shared/filmcraft/fan.fcproj",
 "sequence": "Main edit"}
```

`file` and `sequence` come from `sequences`; without `file` the plugin opens the film's own
project, and when there's none it makes one from `cut`, shotline's cut in the same shape as a
sequence above (the selected takes back to back on V1, their sound on A1, music on A2 and up).
With a new project, `takes` lists every finished take of the film, as in `import` below. A plugin
keeps what it makes under `shared/<plugin name>/`, and only lets the editor itself write its
project file. Returns `{}` once the editor shows it.

### edit (optional)

For an editor plugin: one change to a clip of a sequence from `sequences`, made by the editor
itself (never by writing its project file). Params:

```json
{"film": "/path/to/film", "file": "/path/to/film/shared/filmcraft/fan.fcproj",
 "sequence": "Main edit", "clip": "29",
 "change": {"kind": "replace", "file": "/path/to/film/jobs/01K.../out.mp4", "from": 0.5}}
```

`change` is one of:

- `{"kind": "replace", "file", "from", "length"}`: the file over the clip, from `from` seconds into
  it, at the same place and length; the clip's sound stays when the file has none. With
  `length`, that much of the file instead, and what follows moves by the difference
- `{"kind": "insert", "file", "after", "sound"}`: all of the file put in just before the clip (or
  just after it with `after`), moving what follows later on every track; only its picture unless
  `sound`
- `{"kind": "lut", "file"}`: the clip's input LUT (`.cube`); without `file` it comes off
- `{"kind": "match", "to"}`: the clip's colour matched to the sequence's frame at `to` seconds
- `{"kind": "crossfade", "frames"}`: a dissolve that many frames long into the clip from the one
  before, centred on the cut; 0 takes the one there off
- `{"kind": "sound", "file", "at", "length", "gain"}`: the file on an audio track with room for
  it, starting `at` seconds into the clip's own file; nothing moves. With `length`, only that many
  seconds of it; `gain` (dB, 0 when left out) turns it up or down
- `{"kind": "lift"}`: the clip taken out, on a video or an audio track, leaving its place empty
- `{"kind": "undo", "steps"}`: takes an earlier change back

Returns `{"undo": ..., "saved": true}`. `undo` is whatever the plugin needs to take the change
back; shotline keeps it as it is and sends it as `steps` to undo. It should only touch what the
change touched, so edits made in the editor since stay. `saved` says the change is in the
project file; false when it's only in the open editor so far. An editor that can't be reached
answers with an error saying why.

### export (optional)

For an editor plugin: renders a sequence with the editor's own renderer and waits for the file.
Params: `{"film", "file", "sequence", "out", "saved", "scale"}`, with `out` the video to write
(its extension says the format). With `"saved": true` it renders the file as saved, without going
through an open editor, so changes not saved yet are left out. `scale` (optional) is a fraction of
the sequence's frame size. shotline asks for both for the cut page preview, at 0.5. Returns `{"file": "/path/to/film/renders/Main_edit-20261107-221500.mp4"}`.

### import (optional)

For an editor plugin: a take is done, so it should be at hand in the editor. Params:

```json
{"film": "/path/to/film",
 "takes": [{"name": "01-010#2", "shot": "01-010", "file": "/path/to/film/jobs/01J.../out.mp4"}]}
```

Paths are absolute. Returns `{"sent": 1, "waiting": 0}`: takes now in the editor, and ones the
plugin keeps until it can send them (the editor isn't open). The filmcraft plugin puts them in a
`shotline/<shot>` bin named as the take, in the film's project when FilmCraft was opened from
shotline, and sends the waiting ones next time it opens it.

Leave out optional methods; answer with error code -32601 (method not found).

## Requests

```json
{
  "op": "video.generate",
  "model": "minimax-h3-max-reference-to-video",
  "prompt": "<Picture 1> walks into the trees ...",
  "duration": 8,
  "resolution": "768P",
  "aspect": "9:16",
  "seed": 42,
  "references": [{"kind": "image", "path": "/abs/elements/cast/paka/01.png"},
                 {"kind": "audio", "path": "/abs/jobs/01JB.../line.wav"}],
  "start_frame": "/abs/jobs/01JA.../last.png",
  "end_frame": null,
  "inputs": {"video": "/abs/...", "audio": "/abs/..."},
  "voice": {"voice_id": "..."},
  "params": {"prompt_expansion_mode": "disabled"}
}
```

Only `op` and `model` are always there, plus `duration` (the planned length of the shot) for
video and lip sync ops. A quote may refer to input files that don't exist yet, because later steps
of a take are priced before earlier ones have run; don't read files in `quote`. Paths are absolute and local; uploading them, or turning
them into data URLs, is the plugin's job. References are in the order the prompt numbers them.
When the lines' audio goes along, `lines` says what's in it, one entry a line:

```json
"lines": [{"who": "Nana", "text": "[shout] ...", "audio": 0, "at": 1.5, "shown_in": ["Image 1"]}]
```

`who` is the speaker's name, `text` the words as written with delivery tags, `audio` which audio
reference has it (counting audio references from 0; with `audio_mix` all of them are in the one
clip), `at` the second it starts when known (set by the person, or where the mix put it) and
`shown_in` how the prompt names the speaker's pictures. Putting this into the prompt is the
plugin's job, in whatever way its model follows: fal's h3 takes audio only as a voice to copy and
needs the words or it makes up its own; Venice's plays the mix and needs to know whose lips move
when. `util::delivery` splits the tags from the words.
`params` comes straight from the user's shot or command line; validate it.

text.chat is one round of a conversation, for the agent in the app. It sends the whole talk so
far and the tools the model may call:

```json
{
  "op": "text.chat",
  "model": "claude-haiku-5-5",
  "messages": [
    {"role": "system", "content": "You help make a film ..."},
    {"role": "user", "content": "list the shots in chapter 1"},
    {"role": "assistant", "content": "", "tool_calls": [
      {"id": "call_1", "name": "shot_ls", "arguments": {"chapter": "1"}}]},
    {"role": "tool", "tool_call_id": "call_1", "content": "01-010 Paka walks in"}
  ],
  "tools": [{"name": "shot_ls", "description": "...", "parameters": {"type": "object"}}]
}
```

The answer is the model's next message in the same shape, written to `reply.json` and sent as
the fetch's `data` too: some text, tool calls, or both, with `arguments` an object. Mark models
that can call tools with `"tools": true` in `describe`. Quote the most a round can cost, since
the answer's length isn't known, and report what it did cost in `poll`. Turn off anything the
provider adds to the conversation by itself, like a system prompt of its own.

A user message can carry `"images": ["/abs/path.png", ...]`, pictures the person attached. Only
models marked `"images": true` get them; send each with the message's text (`shotline_plugin::chat`
does this in OpenAI's shape, shrunk to 1536 px) and count them in the quote.

## Errors

Plugin errors use JSON-RPC error code `1` with the details in `data`:

```json
{"jsonrpc":"2.0","id":3,"error":{"code":1,"message":"too many images",
  "data":{"kind":"validation","message":"too many images","field":"references[9]"}}}
```

`kind` is one of `validation`, `content_policy`, `auth`, `quota`, `not_found`, `unsupported`,
`other`. `field` points into the request (`prompt`, `model`, `references[2]`, `inputs.audio`,
`params.seed`) so shotline can tell the user which shot, element or file is the problem. Map the
provider's own errors onto this; for example fal's
`{"detail":[{"loc":["body","reference_image_urls",2],...}]}` becomes `references[2]`.

An unknown model is `validation` with field `model`. An unknown job id is `not_found`.

## Checking a plugin

`shotline plugin doctor <name>` checks `describe`, the environment, `quote` for every model and the
error shapes. It never calls `run`.

Rust plugins can use the `shotline-plugin` crate: implement the `Plugin` trait, call
`shotline_plugin::serve(plugin)` from `main`, and run `shotline_plugin::conformance::check` with
`run_jobs: true` in tests against a mocked API.

## A minimal plugin in Python

```python
#!/usr/bin/env python3
import json, os, sys

MODELS = [{"id": "echo/tts", "op": "audio.tts"}]
jobs = {}

def handle(method, p):
    if method == "describe":
        return {"name": "echo", "version": "0.1.0", "protocol": 1, "env": [], "models": MODELS}
    if method == "quote":
        if p["model"] != "echo/tts":
            raise PluginError("validation", "no such model", "model")
        return {"amount": 0, "unit": "USD"}
    if method == "run":
        jobs[str(len(jobs) + 1)] = p
        return {"job": str(len(jobs))}
    if method == "poll":
        if p["job"] not in jobs:
            raise PluginError("not_found", "no such job")
        return {"state": "done", "cost": {"amount": 0, "unit": "USD"}}
    if method == "fetch":
        os.makedirs(p["output_dir"], exist_ok=True)
        with open(f'{p["output_dir"]}/out.txt', "w") as f:
            f.write(jobs[p["job"]].get("prompt", ""))
        return {"outputs": [{"file": "out.txt", "kind": "data"}]}
    if method == "cancel":
        return {}
    raise NotImplementedError

class PluginError(Exception):
    def __init__(self, kind, message, field=None):
        self.data = {"kind": kind, "message": message, "field": field}

for line in sys.stdin:
    req = json.loads(line)
    resp = {"jsonrpc": "2.0", "id": req["id"]}
    try:
        resp["result"] = handle(req["method"], req.get("params") or {})
    except PluginError as e:
        resp["error"] = {"code": 1, "message": e.data["message"], "data": e.data}
    except NotImplementedError:
        resp["error"] = {"code": -32601, "message": "method not found"}
    print(json.dumps(resp), flush=True)
```
