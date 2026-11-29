# Scenes

A scene is a saved list of typed commands with a name: "Good night" = these lights off, that blind down. On the screen it is one big button.

Code: `crates/vesta-core/src/scene.rs` (types, validation) and `Capabilities::restore_commands` in `capability.rs`; `crates/vesta-hub/src/scenes.rs` (store, routes, running) and `access.rs` (who may call what); on the screen `web/src/scenes/`, `web/src/widgets/scene-button/`, `web/src/editor/SceneDialog.tsx` (the "Add a scene" dialog), `web/src/live/scene-store.ts` and `web/src/api/scenes-api.ts`.

## The one-shot rule

**Activating a scene sends each of its commands once. Nothing else.**

- Every step goes through the same path as a tap on a widget (the runtime's `execute`), with the rights of whoever pressed the button and `confirmed: false`.
- The Hub keeps no "expected state". After the last step is sent, the scene is over: nothing is remembered and nothing is ever sent again.
- If someone presses a wall switch a second later, **the wall switch wins**. A scene never fights the home.
- A device that does not respond fails its own steps. The Hub does not retry them later, not even when the device comes back.

Why: AGENTS.md rule 7 (safe degradation). VESTA adds features; it is never the only way to do something, and it never overrides what a person just did by hand. Systems that keep an "expected state" and re-apply it turn every flaky device and every wall switch into a fight between the person and the software. A scene here is a shortcut for pressing several buttons, with the same weight as pressing them.

## What a scene can hold

| | In a scene |
|---|---|
| `on_off.on` / `on_off.off`, `level.set`, `color_temperature.set`, `color.set`, `fan.*` | yes |
| `cover.open` / `cover.close` / `cover.set_position` on blinds, shutters, curtains, awnings | yes |
| Anything on an endpoint that guards access to the home (`garage_door`, `gate`, `door`, `lock`), including closing | never |
| `lock.*`, `trigger.fire` | never |
| EV chargers (`ev_charger.*`, and any command on an `ev_charger` endpoint) | never: the charger keeps its own rules |
| Robot vacuums | never |
| `on_off.toggle`, `cover.stop` | never: not a state (pressing the scene twice would undo it) |

This is enforced in three places, so no single mistake opens a door:

1. **Saving**: the Hub writes the steps itself with `Capabilities::restore_commands`, which returns nothing for the endpoints above.
2. **Loading**: `Scenes::validate` refuses a `scenes.json` holding a command a scene may never send (a file edited by hand does not load).
3. **Running**: every step is checked against its endpoint's type right before it is sent (`SceneStep::allowed_on`), and the runtime still refuses any sensitive command without confirmation. A refused step is reported as `rejected` / `not_allowed`; the rest of the scene runs.

## Saving: "how they are now"

People never write commands. In the screen editor (press and hold a tile, or **Edit**): **Add → Scenes → Add a scene** → type a name, tick the lights, plugs, fans and blinds that belong to it, **Save how they are now**. The Hub reads the current state of the ticked endpoints and stores the commands that reproduce it; the scene's button is added to the page.

- The list offers what the home has now, grouped by room under the rooms' own names (as named in **Things in your home**). A thing removed from the home is not offered; one ticked and then removed while the dialog is open is left out, and the Hub would skip it anyway.
- The name follows the rule for every name typed on the panel, like the names of phones, things and rooms (`vesta_core::text::typed_name`): spaces around it are dropped, and a name with a control character or one nobody can see or that reorders the text, or longer than 64 characters, is refused (`422 invalid_name`), never silently changed.

| Current state | Stored steps |
|---|---|
| Light off | `on_off.off` (nothing else: a brightness would switch it back on) |
| Light on at 40 % | `level.set 40`, `on_off.on`, then `color_temperature.set` when the white tone is known |
| Fan on, speed 4 | `on_off.on`, `fan.set_direction` (if reversible), `fan.set_speed 4` |
| Blind at 30 % | `cover.set_position 30` (or `cover.open` / `cover.close` for covers without positions) |
| State not known yet, device not responding, set up for monitoring only | nothing; the endpoint is reported as skipped |

`color` (hue and saturation) is not restored yet: the state does not say whether a light is showing its colour or its white tone.

## Running

- Steps run in order within a device and side by side across devices.
- After a step fails, the remaining steps of that endpoint are skipped; after `offline` or `timeout`, so are the remaining steps of that device.
- The answer lists the endpoints that did not take their command (`failed`, with the usual command error codes) and, apart, the ones the scene names that are no longer in the home (`missing`: removed from the settings since the scene was saved; nothing is sent to them). The rest of the scene runs either way. The button then says, in plain words, "2 things did not respond" or "done, but 1 thing in it is no longer in your home".
- Removing a thing from the home does not change the scenes that name it: they keep their steps (the same thing may come back), and those steps are reported as missing for as long as it is gone.
- A scene someone started runs to the end even if their screen drops the connection right after the press.

## Who may do what

Decided in `access.rs`, like every other route, and checked again in each handler (a second lock, as for phones and sign-ins). The panel on the Hub's own screen is an admin; a phone's role is looked up for every request.

| | Admin | Member | Guest |
|---|---|---|---|
| See the scenes (`GET /api/v1/scenes`) | yes | yes | yes |
| Activate a scene | yes | yes | **no** |
| Save, rename or delete a scene | yes | no | no |

A scene never holds a sensitive command, so a guest activating one could not open anything; guests are kept to looking anyway: a scene switches half the home at once, and that is for the people who live there. The steps run with the caller's rights (`CommandRights`), exactly as if they had tapped each tile.

## API

All under the local endpoint (and, for paired phones, through their link), with a session like every other route. Types are exported to `web/src/api/generated/`.

| Route | Who | Body → answer |
|---|---|---|
| `GET /api/v1/scenes` | everyone of the home | → `Scenes` |
| `POST /api/v1/scenes/capture` | admin | `CaptureScene { name, icon?, targets }` → `201` `CapturedScene { scene, skipped }` |
| `PATCH /api/v1/scenes/{id}` | admin | `SceneUpdate { name?, icon? }` → `Scene` |
| `DELETE /api/v1/scenes/{id}` | admin | → `204` |
| `POST /api/v1/scenes/{id}/activate` | admin, member | → `SceneResult { scene_id, targets, failed: [{ target, error }], missing: [target] }` |

Errors are `{ "error": "<code>" }`: `403 not_allowed`, `404 unknown_scene`, `409 too_many_scenes`, `422 invalid_name` (a typed name the shared rule refuses), `422 invalid_scene`, `422 nothing_to_save`, `500 save_failed`; a body that is not a valid request gets `invalid_request`.

Activation is an HTTP request rather than a WebSocket message: a scene has one answer for many commands, needs the caller's role, and has no optimistic state to reconcile (each device's `state` messages update the tiles as usual).

The screens give the home 15 s to answer a request about scenes and 30 s to answer an activation (which waits for every device in the scene); after that the button stops waiting and says the scene could not be started. Pressing it again is harmless: a scene only sets states.

## Storage

`scenes.json`, next to the dashboard file (with `vesta-hubd --home` and in the app, in the home's folder with its other files: [`first-run.md`](first-run.md)), written atomically. Like every other JSON file it is only the persistence format and nobody edits it by hand.

```json
{
  "schema_version": 1,
  "scenes": [
    {
      "id": "good_night",
      "name": "Good night",
      "steps": [
        { "target": "living_room_light/main", "command": { "capability": "on_off", "action": "off" } },
        { "target": "bedroom_blind/main", "command": { "capability": "cover", "action": "set_position", "position": 0 } }
      ]
    }
  ]
}
```

Limits: 32 scenes, 128 steps per scene, names up to 64 characters. `vesta-hubd --dev` keeps scenes in memory. A real home's `scenes.json` is never committed (it is in `.gitignore`, like `config.json` and `dashboard.json`).

A `scenes.json` that cannot be read or is not valid never stops the Hub (`Hub::with_scenes_file`): the home runs without scenes, new ones are kept in memory only, the file is left untouched for someone to look at, and the error is logged. A file that names a thing no longer in the home is valid: it loads whole, and the Hub logs which steps cannot run.

## On the dashboard

A `scene-button` widget has no `target`; `props.scene` holds the scene's id:

```json
{ "type": "scene-button", "col_span": 2, "row_span": 1, "props": { "scene": "good_night" } }
```

The whole tile is the button. It lights up while the scene runs and goes back to rest when the home answered: a scene has no state of its own to show. A button whose scene was deleted stays on the page, disabled, and says the scene no longer exists.

## Not done yet

- Renaming a scene from the screen (the route exists; a scene's button can already be given its own name on a page). Scenes are removed from the editor's **Add** sheet.
- Changing what a scene holds: save a new one instead.
- Telling other screens about a new or renamed scene right away: they reload the list when they reconnect and when the dashboard changes (which is when a new scene's button appears).
- The "Add a scene" list offers every light, plug, fan and blind, including ones set up for watching only; the Hub leaves those out and the screen says how many were left out.
