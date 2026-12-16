//! What the control service tells: `status`, with the journey's state and
//! the reason for it in the navigator's own words, `help`, and the
//! `agentState` line on the client's status board.

use openac_plugin::navigation::GoToState;
use openac_plugin::{Host, TICK_SECONDS};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::wire::{OPS, Reply, clip};
use super::{NOT_IN_WORLD, QUEUED, failure, places};
use crate::coords::METRES_PER_MAP_UNIT;
use crate::destination::DestinationKind;
use crate::plugin::{GoArrow, Here};
use crate::route::{Route, RouteStep, RouteStepKind, hub_at};

/// The status line an agent follows the journey by.
const AGENT_STATE_KEY: &str = "agentState";

/// How many ticks pass at least before it is published again: a second.
const PUBLISH_TICKS: u64 = (1.0 / TICK_SECONDS) as u64 + 1;

/// The most characters of a reason: the navigator's can list every portal
/// in view.
const REASON_CHARS: usize = 600;

/// How the journey stands, in one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Idle,
    Planning,
    Walking,
    Waiting,
    Interacting,
    Arrived,
    Stuck,
    Stopped,
}

/// Every state, with what it means.
const STATES: [(State, &str); 8] = [
    (
        State::Idle,
        "no journey was asked for; a route may be planned and shown",
    ),
    (
        State::Planning,
        "an operation is queued, or its route is being worked out",
    ),
    (State::Walking, "on the way along the route"),
    (
        State::Waiting,
        "the walk is held and goes on by itself: the character fights, another plugin moves it, it is in portal space, or a portal of a dungeon is looked for. If nothing changes for minutes, stop it and choose another way",
    ),
    (
        State::Interacting,
        "using the portal or opening the door that step names; given up after 15 seconds without an answer",
    ),
    (State::Arrived, "at the destination"),
    (
        State::Stuck,
        "the journey ended short of the destination for the reason told; see the help on getting stuck",
    ),
    (
        State::Stopped,
        "someone or something ended the journey: stop, the player, another walk, a death or a log-off. It does not go on by itself",
    ),
];

impl State {
    fn word(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Planning => "planning",
            Self::Walking => "walking",
            Self::Waiting => "waiting",
            Self::Interacting => "interacting",
            Self::Arrived => "arrived",
            Self::Stuck => "stuck",
            Self::Stopped => "stopped",
        }
    }

    fn of(app: &GoArrow) -> Self {
        let view = app.navigator().view();
        let control = &app.control;
        if control.pending() > 0 || app.is_work_queued() {
            Self::Planning
        } else if view.needs_hand {
            Self::Stuck
        } else if view.waiting_for_interaction {
            Self::Interacting
        } else if view.is_navigating {
            match view.last_report.as_ref().map(|report| report.state) {
                Some(GoToState::Waiting) => Self::Waiting,
                _ => Self::Walking,
            }
        } else if view.under_way {
            Self::Waiting
        } else if view.has_arrived {
            Self::Arrived
        } else if view.ended_by_other || control.ended.is_some() {
            Self::Stopped
        } else if view.journey_asked {
            Self::Stuck
        } else if app.is_computing_route() {
            Self::Planning
        } else {
            Self::Idle
        }
    }

    /// Why the journey stands so, as GoArrow or the client says it.
    fn reason(self, app: &GoArrow, here: &Here) -> Option<String> {
        let view = app.navigator().view();
        let walk = view
            .last_report
            .as_ref()
            .and_then(|report| report.reason.as_deref());
        let of_goarrow = view.failure_reason.as_deref();
        let reason = match self {
            Self::Planning if app.is_computing_route() => app.nav_status_text(here),
            Self::Planning if here.portal_space => "Waiting to leave portal space.",
            Self::Planning if app.control.waits_for_lifestone(app.ticks()) => {
                "Waiting for the trip to the lifestone."
            }
            Self::Planning => return None,
            // A report of an earlier walk says nothing of a wait between
            // two.
            Self::Waiting if !view.is_navigating => failure(view)?,
            Self::Waiting => walk.or(of_goarrow)?,
            Self::Walking => of_goarrow.or(walk)?,
            Self::Interacting => match &view.waiting_for_door {
                Some(door) => return Some(format!("Waiting for door '{door}' to open.")),
                None => of_goarrow?,
            },
            Self::Arrived => return None,
            Self::Stuck => failure(view)?,
            Self::Stopped => app.control.ended.as_deref().or(failure(view))?,
            Self::Idle if !here.available => NOT_IN_WORLD,
            Self::Idle => failure(view).unwrap_or_else(|| app.nav_status_text(here)),
        };
        let reason = reason.trim();
        (!reason.is_empty()).then(|| clip(reason, REASON_CHARS))
    }
}

/// Metres as JSON, to a tenth; `null` for none.
fn metres(map_units: f64) -> Value {
    let metres = map_units * METRES_PER_MAP_UNIT;
    if metres.is_finite() {
        json!((metres * 10.0).round() / 10.0)
    } else {
        Value::Null
    }
}

/// How long a step's walk is, map units: none for a portal or a recall, and
/// for a walk inside a hub, whose places the data puts all at one point.
fn walk_of(steps: &[RouteStep], step: &RouteStep) -> Option<f64> {
    (step.kind == RouteStepKind::Travel && hub_at(steps, step.to.coords).is_none())
        .then_some(step.distance)
}

fn route_json(route: &Route) -> Value {
    let steps = route.steps();
    let listed: Vec<Value> = steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            json!({
                "step": index + 1,
                "does": step.to_string(),
                "metres": walk_of(steps, step).map_or(Value::Null, metres),
            })
        })
        .collect();
    json!({
        "steps": listed,
        "walk_metres": metres(route.total_distance()),
        "portals": route.portal_count(),
        "note": (!route.description.is_empty()).then_some(&route.description),
    })
}

/// What is left to walk, map units: the walk under way from where the
/// character stands, as far as its map position tells, and those after it.
fn walk_left(route: &Route, here: &Here) -> f64 {
    let steps = route.steps();
    steps
        .iter()
        .enumerate()
        .filter_map(|(index, step)| {
            let planned = walk_of(steps, step)?;
            Some(if index == 0 && here.outdoors() {
                here.position.coordinates().distance_to(step.to.coords)
            } else {
                planned
            })
        })
        .sum()
}

/// The step under way or next, in words.
fn step_text(app: &GoArrow) -> Option<String> {
    let destination = app.destination();
    match destination.current_route().map(Route::steps) {
        Some([first, ..]) => Some(first.to_string()),
        Some([]) => None,
        None => app
            .navigator()
            .view()
            .is_navigating
            .then(|| format!("Walk: {}", destination.target_name())),
    }
}

fn steps_left(app: &GoArrow) -> Option<usize> {
    app.destination().current_route().map(Route::step_count)
}

fn destination_json(app: &GoArrow) -> Value {
    let destination = app.destination();
    let Some(target) = destination.target() else {
        return Value::Null;
    };
    let kind = match destination.kind() {
        DestinationKind::Location => return places::json(app.database(), target),
        DestinationKind::Object => "Object",
        _ => "Coordinates",
    };
    places::unlisted(&target.name, kind, target.coords.ns, target.coords.ew)
}

/// The answer to `status`.
pub(super) fn status(app: &GoArrow, host: &mut Host<'_>) -> Reply {
    let here = Here::read(host);
    let state = State::of(app);
    let control = &app.control;
    let ticks = control
        .state
        .filter(|(seen, _)| *seen == state)
        .map_or(0, |(_, since)| app.ticks() - since);
    let route = app.destination().current_route();
    let view = app.navigator().view();
    let started_by = (view.journey_asked || control.ended.is_some() || control.walks_on)
        .then(|| control.started_by.as_deref().unwrap_or("player"));
    let can_resume = here.available && super::resume_refusal(app).is_none();
    Reply::ok()
        .with("state", state.word())
        .with("reason", state.reason(app, &here))
        .with(
            "state_seconds",
            (ticks as f64 * TICK_SECONDS).floor() as u64,
        )
        .with("destination", destination_json(app))
        .with("started_by", started_by)
        .with("step", step_text(app))
        .with("steps_left", steps_left(app))
        .with(
            "metres_left",
            route.map_or(Value::Null, |route| metres(walk_left(route, &here))),
        )
        .with("route", route.map(route_json))
        .with("can_resume", can_resume)
        .with("pending", control.pending())
        .with(
            "last_error",
            control
                .last_error
                .as_ref()
                .map(|(op, why)| json!({"op": op, "text": clip(why, REASON_CHARS)})),
        )
}

/// What `agentState` says.
#[derive(Debug, Serialize)]
struct AgentState {
    state: &'static str,
    step: Option<String>,
    steps_left: Option<usize>,
}

/// The end of a tick: how long the state lasts, and `agentState` on the
/// client's status board, when it changed and at most once a second.
pub(super) fn follow(app: &mut GoArrow, host: &mut Host<'_>) {
    let now = app.ticks();
    let state = State::of(app);
    if app.control.state.is_none_or(|(seen, _)| seen != state) {
        app.control.state = Some((state, now));
    }
    if now < app.control.publish_at {
        return;
    }
    let line = serde_json::to_string(&AgentState {
        state: state.word(),
        step: step_text(app),
        steps_left: steps_left(app),
    })
    .unwrap_or_default();
    if app.control.published.as_ref() == Some(&line) {
        return;
    }
    app.control.publish_at = now + PUBLISH_TICKS;
    if host.status_publish(AGENT_STATE_KEY, Some(&line)) {
        app.control.published = Some(line);
    }
}

/// What there is to know besides the operations, by subject.
const ABOUT: [(&str, &str); 7] = [
    (
        "what",
        "GoArrow takes the character across Dereth, the world of Asheron's Call: it knows places by name, works out a route over walks and portals, and walks it, using the portals, opening doors that block the way, and looking for the way out of a dungeon. You say where to; it does the rest. The player sees the route and can stop it at any time.",
    ),
    (
        "asking",
        "Send a JSON object with op and its members; every answer is an object with ok and notice (text or null). With the notice \"on the next tick\" the operation is queued: ask status what came of it, and look at last_error. One that fails drops those queued after it. An unknown op or member is refused by name.",
    ),
    (
        "units",
        "Places are given in map units as the game shows coordinates (42.1N, 33.6E); in numbers, north and east are positive. One map unit is 240 metres. Every other distance is in metres. A place's coordinates are only as exact as the list of places, so what is at it may stand some way off.",
    ),
    (
        "monsters",
        "GoArrow neither fights nor avoids the monsters on the way. If the plugin MossTank is there, its service acdream.mosstank/control can fight, heal and loot meanwhile; its own route (its navigation) should be off then. While the character fights or another plugin has hold of its movement the walk waits, and goes on by itself afterwards.",
    ),
    (
        "stuck",
        "When the straight way is blocked GoArrow tries up to 12 detours by itself. When nothing helps, the state is stuck and reason says why. resume plans again from where the character stands and tries once more. If it fails at the same step again, block that step by its number and resume: the route then goes another way. The walk from where the character stands is often no link that can be blocked; block then refuses and names the next step that can be, mostly the portal that walk leads to. A block lasts until the character logs off. It does not know which portals this character may not use (level, quest); the server refuses those, and block is for them too. It cannot plan from inside a building that has no portal: walk out of it first, by other means. When route.note says direct walk, it knows no route and would walk straight there.",
    ),
    (
        "ends",
        "A journey ends when it arrives, gets stuck or is stopped, when the player moves the character or chooses another destination, when another walk takes over, and when the character dies or leaves the world. After a death or a relogin nothing walks on by itself: ask for resume or go when the character is ready for it. Asked for right after a death, they wait until the character is back from the trip to its lifestone.",
    ),
    (
        "limits",
        "The service runs no chat or command line, and neither changes where the places are downloaded from nor reads or writes a file you name.",
    ),
];

/// Everything in words, for a caller that knows nothing of GoArrow.
pub(super) fn help() -> Reply {
    let ops: Vec<Value> = OPS
        .iter()
        .map(|op| {
            let members: Map<String, Value> = op
                .members
                .iter()
                .map(|(name, what)| ((*name).to_owned(), json!(what)))
                .collect();
            json!({"op": op.name, "does": op.does, "members": members})
        })
        .collect();
    let words = |pairs: &[(&str, &str)]| -> Map<String, Value> {
        pairs
            .iter()
            .map(|(name, what)| ((*name).to_owned(), json!(what)))
            .collect()
    };
    let states = STATES.map(|(state, what)| (state.word(), what));
    debug_assert!(ABOUT.iter().any(|(_, what)| what.contains(QUEUED)));
    Reply::ok()
        .with("about", words(&ABOUT))
        .with("ops", ops)
        .with("states", words(&states))
        .with("example", json!({"op": "go", "to": "Holtburg"}))
        .with(
            "example_means",
            "Walk to the town of Holtburg. Then ask {\"op\":\"status\"} now and again until state is arrived, stuck or stopped.",
        )
}
