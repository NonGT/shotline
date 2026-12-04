# shotline

A CLI for making AI films one shot at a time.

You write a story bible, define your cast/sets/props with anchor images and voices, break the
story into chapters and shots, then generate takes and pick the good ones. Shots marked as "continue" start
from the last frame of the previous take, so scenes flow instead of jumping. At the end it stitches
the selected takes into one video.

There's no built-in chat. If you want a co-director, add `shotline mcp` to any MCP client as a
stdio server, e.g. for Claude Code:

```
claude mcp add shotline -- shotline mcp -C ~/films/my-film
```

The tools are the CLI's commands. Taking a shot only shows the price until the agent calls again
with `confirm: true`, and budgets in `shotline.toml` are enforced either way. What the agent is told
about the workflow is in [agent/CO_DIRECTOR.md](agent/CO_DIRECTOR.md).

Very early. So far you can set up a project, add cast/sets/props with anchor images, break it
into chapters and shots, preview the exact prompt each shot would send, and install and check
plugins, quote and generate takes (fal, Venice, ElevenLabs voices, WaveSpeed lip sync) with
every cost on record, chain continue shots, and render the cut with colour matching and music.
`shotline ui` opens a small desktop app to browse and edit the film, play takes (two side by side
if you like) and the cut, pick takes, see costs and commit to git. A new film starts its own git
history unless you pass `--no-git`. On Linux building it needs ALSA headers
(`libasound2-dev`). The plan is in [docs/DESIGN.md](docs/DESIGN.md).

```
cargo install --path crates/shotline-cli
shotline init my-film && cd my-film
shotline element add cast "Paka" --desc "team lead, 30s"
shotline element anchor paka --file paka.png   # or --generate
shotline chapter add "Into the forest"
shotline shot add 1 --plot "ผกาเดินเข้าป่า"
shotline shot draft 01-010                      # English prompt from the plot
shotline prompt 01-010
shotline ui
```

Video models, TTS, lip sync, upscalers and anything else are plugins: small programs in any
language that speak a JSON protocol over stdio ([docs/PLUGINS.md](docs/PLUGINS.md)). fal is built in. Every paid step is quoted first
and recorded in an append-only ledger per film.

The plugins in `plugins/` install with `cargo install --path plugins/venice` (and so on) and are
found on PATH. `shotline plugin ls` shows what's there and `shotline plugin doctor <name>` checks
one without spending anything. `plugins/local` upscales and interpolates for free with ffmpeg (and
RIFE if you have `rife-ncnn-vulkan`), for use in recipes.

`plugins/openai` is a chat model for the built-in agent from any API in OpenAI's shape: OpenAI,
or OpenRouter, Groq, a local Ollama and others with `OPENAI_BASE_URL`. OpenAI doesn't publish
prices through its API, so list the models you want with theirs in USD per million tokens in and
out, e.g. `OPENAI_MODELS=gpt-5.5-mini=0.25/2`. OpenRouter's list has prices already, and a
server on localhost is free.

`plugins/anthropic` is Claude for the agent, with `ANTHROPIC_API_KEY`. The current models and
their prices are built in; `ANTHROPIC_MODELS` replaces the list, e.g.
`ANTHROPIC_MODELS=claude-sonnet-5-5,claude-x=3/15`.

Needs ffmpeg. API keys go in your environment or `~/.config/shotline/.env`, which the app's
Preferences writes for you.

MIT licensed. The app has Inter and Noto Sans Thai built in, under the SIL Open Font License
(`assets/fonts/Inter-OFL.txt`, `assets/fonts/OFL.txt`), and the Phosphor icons, under MIT
(`assets/fonts/Phosphor-LICENSE.txt`).
