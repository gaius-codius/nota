# The settings file

nota's clean-up job asks a language model, the **local decider**, which
terms the transcript got wrong. It runs on your machine, in llama.cpp's
`llama-server`. For now you tell nota where that server and its model are,
in a settings file. A later version will download its own.

## Where the file is

The file is `settings.toml` in nota's config folder:

- `$XDG_CONFIG_HOME/nota/settings.toml`, if `XDG_CONFIG_HOME` is set to an
  absolute path
- otherwise `~/.config/nota/settings.toml`

nota doesn't create it. Without the file, the local decider is simply not
set up, and nota doesn't start a server.

nota reads the file each time it needs the decider, so a change takes
effect the next time, with no need to restart nota.

## Where its status shows

Setup's engines screen (`m` on the new recording screen) lists the local
decider with its status: `✓ ready`, `○ not set up` when the file names no
program or no model, or `!` and the reason when it names one nota can't
use. The same screen offers your own `claude` and `codex` CLIs instead,
marked `☁` because the transcript leaves your machine, and the endpoint
the settings name, if they name one (see "The endpoint"). `space` chooses
one for this recording, and `d` makes it the default.

## A complete example

Copy this into the settings file (see above) and change the paths to yours:

```toml
[local_decider]
program = "~/llama.cpp/build/bin/llama-server"
model = "~/models/decider.gguf"
device = "Vulkan0"
# socket_dir = "/run/user/1000/nota"

[clean_up]
# similarity_precheck = false
```

The file holds the table `[local_decider]`, with the four keys below. All
of them are text, in quotes. It may also hold `[hotword_pass]` (see "The
hotword pass"), `[clean_up]` (see "The clean-up table") and `[endpoint]`
(see "The endpoint"); any other table is a mistake. You can leave out any of them.

## The keys

### `program`

The `llama-server` to run. Either:

- a path to it, such as `"~/llama.cpp/build/bin/llama-server"`, or
- a bare name with no `/`, such as `"llama-server"`, which nota looks for in
  the folders on your `PATH`. Folders on `PATH` that aren't absolute are
  skipped.

It must be a file you're allowed to run.

### `model`

The model file the server loads, a `.gguf` file. A path.

### `device`

Where the model runs:

- `"cpu"` (any case) runs it on the CPU alone.
- One GPU's name runs all of it on that GPU. Use the name
  `llama-server --list-devices` prints, such as `"Vulkan0"` or `"CUDA0"`.
  Name only one GPU: a list such as `"Vulkan0,Vulkan1"` isn't accepted, and
  neither is `"none"`.

Without `device`, the model runs on the CPU.

### `socket_dir`

The folder for the socket nota talks to the server through. A path.

Without it, nota uses its folder in your runtime folder,
`$XDG_RUNTIME_DIR/nota` (often `/run/user/<your user id>/nota`). Most people
never need to set it.

nota creates the folder if it's missing, readable only by you. If the folder
is already there, it must be readable only by you (no group or other
permissions, as `chmod 700` leaves it), or the server won't start.

## The hotword pass

After the final transcript, nota listens to each part of the recording
again with the terms from the session's packs boosted, and compares what
it hears with the final transcript to find terms it misheard. The table
`[hotword_pass]` says how strongly the terms are boosted:

```toml
[hotword_pass]
boost = 2.0
```

### `boost`

A number above 0 and at most 10, such as `2.0` or `3`. A higher boost
makes the terms more likely to be heard, whether they were said or not.
Without it (or without the table), nota uses 2.

nota reads it each time the hotword pass runs. If it isn't a number in that
range, the hotword pass for each session fails with a message naming the
setting, as "the hotword pass's boost can't be used:" and then one of the
messages in "When the decider is unavailable" (if the file can't be read)
or "the settings `<file>` aren't usable:" with one of these reasons:

| Reason | What to fix |
|---|---|
| hotword_pass isn't a table | Write it as the table `[hotword_pass]`, with `boost` on the line below. |
| nota has no setting hotword_pass.`<key>` | The table holds only `boost`. Check the key's spelling, or remove it. |
| hotword_pass.boost isn't a number | Write the number without quotes, such as `boost = 2.0`. |
| hotword_pass.boost must be a number above 0 and at most 10: `<value>` | Give a number in that range. |

## Paths

`program` (when it has a `/`), `model` and `socket_dir` are paths. Each must
be either:

- absolute, starting with `/`, such as `"/opt/models/decider.gguf"`, or
- in your home folder, starting with `~/`, such as `"~/models/decider.gguf"`.

Other relative paths (`"models/decider.gguf"`, `"./llama-server"`) aren't
accepted, and nor is `~user/`. Environment variables such as `$HOME` aren't
expanded.

## The clean-up table

### `similarity_precheck`

`true` or `false`, with no quotes. Before asking the decider about a
candidate, nota compares its letters with the term's. When they're too far
apart for the fix ever to be applied, it doesn't ask, unless the recogniser
was unsure of those words. A session transcribed before nota kept how sure
the recogniser was has nothing to say that, so there nota never asks about
such a candidate.

On by default: on the bench it changed no fix and saved about a fifth of
the decider's questions. Without the key, without the `[clean_up]` table,
or without a settings file, it's on; `false` turns it off. If the settings
file can't be used, the clean-up job doesn't start the decider at all, and
the engines screen says what's wrong with the file.

## The endpoint

Instead of the local decider, clean-up can ask a server that speaks
OpenAI's chat API and that nota doesn't run: `llama-server` started by
you, Ollama, or a server on another machine. The table `[endpoint]` names
it:

```toml
[endpoint]
url = "http://localhost:8002/v1"
model = "gpt-oss-20b"
```

With the table, the engines screen lists it under "Fix terms", named by
its model, with its host and port (`localhost:8002`). Without the table
there's no such row. Its status:

- `✓ ready` when it's on this machine (`localhost`, or an address such as
  `127.0.0.1` or `[::1]`) and takes a connection;
- `○ offline` when it's on this machine and doesn't;
- `☁ cloud` when it's anywhere else, a machine on your own network
  included: choosing it sends the transcript and its terms to that host,
  and Setup says so. nota doesn't try to reach it until clean-up runs.

A recording that chose the endpoint keeps the address the screen showed
it at (Setup's engines screen, or Home for `R`). If the settings name
another address by the time clean-up runs, clean-up doesn't send the
transcript there: it waits, and Processing says why. Put the old address
back to let it run. If you choose the endpoint while the settings name
none that can be used, the recording uses the local decider instead, and
nota says so when it closes.

### `url`

The address the server's API is under, as other clients take it, such as
`"http://localhost:11434/v1"` for Ollama. Text, in quotes. Only `http://`
for now, with no user name or password in it: a server that needs TLS or
a key waits for a later version.

### `model`

The model to ask for, as the server names it. Text, in quotes. Without it,
nota names none, and the server uses its own; the engines screen then
calls it `endpoint`.

## When the decider isn't set up

If there's no settings file, or the file doesn't give both `program` and
`model`, the local decider is **not set up**. That isn't an error: nota just
doesn't start a server. To set it up, give both keys.

## When the decider is unavailable

When the file is there but the decider can't be used, nota says why, in one
of the messages below. `<file>` stands for the settings file's path, and the
other `<…>` for what the message names. No server is started until it's
fixed.

| Message | What to fix |
|---|---|
| no home directory to find the settings in | nota found no home folder. Set `HOME` to your home folder. |
| the settings `<file>` can't be read: `<reason>` | Make the file readable by you (often `chmod 644 <file>`), or fix what the reason names. |
| the settings `<file>` are too big: over 65536 bytes | The file can be at most 64 KiB. It needs only a few lines: remove the rest. |
| there's no llama-server to run at `<path>` | `program` names a path with nothing there, or a file you can't run. Fix the path, or make the file runnable (`chmod +x <path>`). |
| `<name>` isn't in any PATH folder | `program` is a bare name, and no folder on `PATH` has a runnable file by that name. Give its full path instead, or add its folder to `PATH`. |
| the model isn't at `<path>` | `model` names a path with no file there. Fix the path. |
| no folder for the server's socket: set socket_dir, or XDG_RUNTIME_DIR | There's no runtime folder to put the socket in. Set `socket_dir` to a folder that only you can read, or log in through a session that sets `XDG_RUNTIME_DIR`. |
| nota's own program can't be found: `<reason>` | nota starts the server through its own program, and couldn't find it, often because it was replaced or removed while running. Restart nota. |
| the settings `<file>` aren't usable: `<reason>` | The file has a mistake. The reason says which; see the next table. |

These are the reasons the last message gives:

| Reason | What to fix |
|---|---|
| not UTF-8 text | Save the file as UTF-8. |
| not TOML: `<detail>` | The file isn't valid TOML. The detail names the line. Check the quotes around each value. |
| nota has no setting `<key>` | The file has a table or key outside `[local_decider]`, `[hotword_pass]`, `[clean_up]` and `[endpoint]`. Move a key such as `program` under the `[local_decider]` line, check the table's spelling, or remove it. |
| local_decider isn't a table | `local_decider` is written as a value. Write it as the table `[local_decider]`, with the keys on the lines below. |
| nota has no setting local_decider.`<key>` | That key isn't one of `program`, `model`, `device` and `socket_dir`. Check its spelling, or remove it. |
| local_decider.`<key>` isn't text | Put the value in quotes. |
| clean_up isn't a table | `clean_up` is written as a value. Write it as the table `[clean_up]`, with its key on the line below. |
| nota has no setting clean_up.`<key>` | That key isn't `similarity_precheck`. Check its spelling, or remove it. |
| clean_up.similarity_precheck isn't true or false | Write `true` or `false`, with no quotes. |
| endpoint isn't a table | `endpoint` is written as a value. Write it as the table `[endpoint]`, with its keys on the lines below. |
| nota has no setting endpoint.`<key>` | That key isn't `url` or `model`. Check its spelling, or remove it. |
| endpoint.`<key>` isn't text | Put the value in quotes. |
| endpoint.url is missing | The table names no address. Give `url`, or remove the table. |
| endpoint.url can't be used: `<reason>` | The reason says what's wrong with the address; see "The endpoint". |
| endpoint.model is empty | Give the model's name, or remove the key. |
| local_decider.program is empty | Give the program's path or name, or remove the key. |
| local_decider.`<key>` starts with ~/ but there's no home directory | nota found no home folder. Set `HOME`, or give an absolute path. |
| local_decider.`<key>` must be an absolute path or start with ~/: `<text>` | Write the path in full from `/`, or from `~/` (see "Paths"). |
| local_decider.device must be cpu or one GPU's name, as llama-server lists it: `<text>` | Write `"cpu"`, or one name from `llama-server --list-devices`, with no commas. |
