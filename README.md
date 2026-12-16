# GoArrow

Navigation for the openAC-rust Asheron's Call client: a WebAssembly port of
GoArrow (Digero's Decal plugin, by way of Kaldor Greybear's VVS Edition and
johanlundberg's OpenAC port). Pick a place or map coordinates; GoArrow finds
a route over walks, portals and recalls, points the way, and can walk it.

```powershell
scripts/check.ps1   # format, lint, test, build target/wasm32-unknown-unknown/release/goarrow.wasm
```

Deliberate differences from OpenAC-GoArrow are in `DIVERGENCES.md`. MIT
(`LICENSE`); credits in `NOTICE.md`.

To install by hand, copy `plugin.json`, the built `goarrow.wasm` and the
`portals` folder into one folder under the client's plugins folder (the
window's markup is built into the module). `/go help` lists the commands.

GoArrow ships no places. When it starts with none cached it downloads them
(once, then from its cache) from the address in Options, or from
Darktorizo's GoArrow data when none is set; the setting
`DownloadDataAtStart` turns that off.

`portals/ace-portals.json` is the table of every portal in the world (where it
stands and where it leads), extracted from the ACE world database by
`tools/ace-portals.ps1`; it is AGPL-3.0 (`portals/LICENSE-AGPL-3.0.txt`), a
separate work read at run time (see `NOTICE.md`). GoArrow takes Atlas portal
arrivals from it where it has the portal. Without it GoArrow finds
dungeon exits by exploring and uses the Atlas arrivals, as before. (The
folder is not called `data`: the client keeps that name in a plugin's folder
for the player's own files, and the launcher refuses a package that ships
one.)

## The control service

GoArrow offers other plugins, and the client on behalf of an AI agent, a
plugin service, `openac.goarrow/control`: the caller says where to, GoArrow
finds the way and walks it. A request is a JSON object with `op`, the answer
one with `ok` and `notice`. `help` tells every operation, the units and the
states in words.

| op | members | |
|---|---|---|
| `help`, `status` | | |
| `find` | `name`, `limit` | places by name, each with an `id` |
| `plan` | `to`, or `north_south` and `east_west` | the route, without walking |
| `go` | as `plan` | plans it and walks it |
| `stop`, `resume` | | |
| `block` | `step`, `note` | keep routes off that step for now |

Walk to Holtburg:

```json
{"op":"go","to":"Holtburg"}
```

- `plan`, `go`, `resume` and `block` are queued and answered with
  `"notice":"on the next tick"`. `status` shows what came of them: `state`
  (`idle`, `planning`, `walking`, `waiting`, `interacting`, `arrived`,
  `stuck` or `stopped`), `reason`, the `route`, what is left of it, and
  `last_error`. A step that fails drops those queued after it.
- A name that fits more than one place moves nothing: the answer lists the
  `matches`, and the `id` of one says which is meant. A place called exactly
  so is taken before those that only contain the name.
- `go` walks whether or not "Walk it" is on, and leaves that setting alone.
- `status` and `stop` are about the player's journeys too, and `/go stop`, the
  window's Stop and another destination end the service's. `stop` is never
  refused.
- A death or a log-off ends any journey that has not arrived. Nothing walks on by itself afterwards;
  `resume` or `go` does.
- `block` lasts until the character logs off and saves nothing, so one
  character's level limit takes no portal from the others; the player's
  `/go block` is for good. A step that is no link of the network (the walk from
  where the character stands) is refused, with the next that can be blocked.
- A journey of the service's that is `stuck` or `stopped` stays so until
  `resume` or `go`, whatever the character does meanwhile.
- There is no operation that runs a chat or command line, changes the download
  address, or reads or writes a file by name.
- The status line `agentState`
  (`{"state":"walking","step":"Walk: Holtburg (310 m)","steps_left":1}`) is
  published when it changes, at most once a second.
