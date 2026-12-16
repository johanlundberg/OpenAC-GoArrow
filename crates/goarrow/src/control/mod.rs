//! GoArrow's control service, `openac.goarrow/control`: another plugin, or
//! the client on behalf of an AI agent, finds places and travels with it. A
//! request and its answer are JSON objects ([`wire`]).
//!
//! The service has what the player has with `/go` and the Route tab: the
//! same places, the same route planner and the same navigator. It has no
//! way to run a chat or command line, to change where the places are
//! downloaded from, or to name a file.
//!
//! A request comes as a callback, between ticks. What only reads, and a
//! stop, is done at once; what plans, asks the server or starts a walk is
//! queued ([`Step`]) and begun on the ticks that follow, one after the
//! other. The answer then says only that it is queued; `status` shows what
//! came of it.
//!
//! A journey is the player's and the service's alike: `status` and `stop`
//! are about the one under way, whoever asked for it, and what the player
//! does ends the service's ([`crate::GoArrow`]'s `end_journey`).

mod places;
mod report;
mod wire;

use std::collections::VecDeque;
use std::rc::Rc;

use openac_plugin::services::ServiceRequest;
use openac_plugin::{Host, TICK_SECONDS};
use serde_json::Value;

use crate::location::Location;
use crate::navigator::NavView;
use crate::plugin::{GoArrow, Here, Work, say};
use places::Found;
use report::State;
use wire::{Goal, Reply, Request};

/// The service's name; the client scopes it as `<plugin id>/control`.
const SERVICE_NAME: &str = "control";

/// What the service says of itself.
const SERVICE_DESCRIPTION: &str = "Takes the character across Dereth: finds places by name, plans routes over walks and portals, and walks them. Takes and answers JSON; send {\"op\":\"help\"} for every operation.";

/// Why a journey or a queued step ended with the stay in the world.
pub(crate) const LEFT_THE_WORLD: &str = "the character left the world";

const NOT_IN_WORLD: &str = "no character is in the world";

/// What a queued step's answer says.
const QUEUED: &str = "on the next tick";

/// How long a block holds, as its answer says it.
const BLOCK_LASTS: &str = "until the character logs off; nothing is saved";

/// The most steps that wait at once.
const STEPS_AT_MOST: usize = 16;

/// How many ticks a step waits at most for the trip to the lifestone after
/// a death (30 s), should the client not tell of it.
const DEATH_TICKS: u64 = (30.0 / TICK_SECONDS) as u64;

/// Where a step goes.
#[derive(Debug, Clone)]
enum Target {
    /// A place.
    Place(Rc<Location>),
    /// A point of the map: north-south, east-west.
    Point(f64, f64),
}

/// A step taken on a tick.
#[derive(Debug, Clone)]
enum Step {
    Plan(Target),
    Go(Target),
    Resume,
    /// A route step by its index, its text as the caller saw it, and the
    /// note.
    Block(usize, String, String),
}

impl Step {
    fn op(&self) -> &'static str {
        match self {
            Self::Plan(_) => "plan",
            Self::Go(_) => "go",
            Self::Resume => "resume",
            Self::Block(..) => "block",
        }
    }

    /// It makes the character walk.
    fn walks(&self) -> bool {
        matches!(self, Self::Go(_) | Self::Resume)
    }
}

/// A step asked for, and the plugin that asked.
#[derive(Debug)]
struct Asked {
    step: Step,
    caller: String,
}

/// What the service was asked and what came of it.
#[derive(Debug, Default)]
pub(crate) struct ControlState {
    handle: Option<u32>,
    queue: VecDeque<Asked>,
    /// The step begun and not judged yet: its route is being worked out.
    begun: Option<Step>,
    /// What went wrong with a step since the last one was queued.
    last_error: Option<(&'static str, String)>,
    /// The journey under way, or the last one, is the service's: it walks
    /// whatever "Walk it" says.
    walks_on: bool,
    /// The plugin that asked for the journey; none for the player's.
    started_by: Option<String>,
    /// Why the last journey ended, when someone ended it.
    ended: Option<String>,
    /// The tick the character died, until it lands at its lifestone.
    died: Option<u64>,
    /// The state and the tick it was first seen.
    state: Option<(State, u64)>,
    /// `agentState` as last published, and the tick it may be again.
    published: Option<String>,
    publish_at: u64,
}

impl ControlState {
    /// Whether a service request is for this service.
    pub(crate) fn is_asked(&self, request: &ServiceRequest) -> bool {
        self.handle == Some(request.handle)
    }

    /// Whether the journey is the service's, which walks whatever the
    /// player's "Walk it" says.
    pub(crate) fn walks_on(&self) -> bool {
        self.walks_on
    }

    /// No journey of the service's, and nothing to say of an earlier one:
    /// the player pressed Go, or another destination was set.
    pub(crate) fn forget_journey(&mut self) {
        self.walks_on = false;
        self.started_by = None;
        self.ended = None;
    }

    /// The player pressed Resume: a journey of the service's stays one
    /// unless it was ended.
    pub(crate) fn player_resumed(&mut self) {
        self.ended = None;
        if !self.walks_on {
            self.started_by = None;
        }
    }

    /// The character died: what is queued waits for the trip to its
    /// lifestone, which a walk begun before it would be lost in.
    pub(crate) fn died(&mut self, now: u64) {
        self.died = Some(now);
    }

    /// The character came out of portal space.
    pub(crate) fn landed(&mut self) {
        self.died = None;
    }

    fn waits_for_lifestone(&self, now: u64) -> bool {
        self.died.is_some_and(|died| now - died < DEATH_TICKS)
    }

    /// The journey ended, if there was one, and what was queued counted on
    /// it.
    pub(crate) fn journey_ended(&mut self, journey: bool, why: &str) {
        self.walks_on = false;
        if journey {
            self.ended = Some(why.to_owned());
        }
        if let Some(op) = self.first_op() {
            self.fail(op, why);
        }
    }

    /// The step begun, or else the first one queued.
    fn first_op(&mut self) -> Option<&'static str> {
        self.begun
            .take()
            .or_else(|| self.queue.pop_front().map(|asked| asked.step))
            .map(|step| step.op())
    }

    /// A step failed: what was queued after it counted on it, so it is
    /// dropped too, and said with the failure.
    fn fail(&mut self, op: &'static str, why: &str) {
        self.begun = None;
        let dropped = self.drop_queue();
        self.last_error = Some((
            op,
            if dropped.is_empty() {
                why.to_owned()
            } else {
                format!("{why} (dropped with it: {})", dropped.join(", "))
            },
        ));
    }

    fn drop_queue(&mut self) -> Vec<&'static str> {
        self.queue.drain(..).map(|asked| asked.step.op()).collect()
    }

    /// How many steps are not done yet.
    fn pending(&self) -> usize {
        self.queue.len() + usize::from(self.begun.is_some())
    }

    /// Whether a journey is about to begin.
    fn journey_waits(&self) -> bool {
        self.begun.as_ref().is_some_and(Step::walks)
            || self.queue.iter().any(|asked| asked.step.walks())
    }
}

/// Offers the service; without it GoArrow works as before.
pub(crate) fn offer(app: &mut GoArrow, host: &mut Host<'_>) {
    match host.register_service_raw(SERVICE_NAME, SERVICE_DESCRIPTION) {
        Ok(handle) => app.control.handle = Some(handle),
        Err(error) => host.warn(&format!(
            "GoArrow: The control service is not offered: {error}."
        )),
    }
}

/// The answer to one request, a JSON object whatever was asked.
pub(crate) fn answer(app: &mut GoArrow, host: &mut Host<'_>, request: &ServiceRequest) -> Vec<u8> {
    let reply = match wire::read(&request.payload) {
        Err(why) => Reply::refused(why),
        Ok(Request::Help) => report::help(),
        Ok(Request::Status) => report::status(app, host),
        Ok(Request::Find { name, limit }) => find(app, &name, limit),
        Ok(Request::Stop) => stop(app, host, &request.caller_id),
        Ok(asked) => queue(app, host, asked, &request.caller_id).unwrap_or_else(|refusal| *refusal),
    };
    reply.bytes()
}

/// Why places cannot be looked up yet.
fn places_refusal(app: &GoArrow) -> Option<String> {
    (!app.is_loaded())
        .then(|| "GoArrow is still reading its places; try again in a moment".to_owned())
}

fn find(app: &GoArrow, name: &str, limit: usize) -> Reply {
    if let Some(why) = places_refusal(app) {
        return Reply::refused(why);
    }
    let found = places::named_like(app.database(), name);
    let reply = if app.database().location_count() == 0 {
        Reply::noticed(no_places(app))
    } else if found.is_empty() {
        Reply::noticed("no place has that in its name")
    } else {
        Reply::ok()
    };
    with_matches(app, reply, &found, limit)
}

fn no_places(app: &GoArrow) -> String {
    format!("GoArrow has no places: {}", app.data_status(0))
}

fn with_matches(app: &GoArrow, reply: Reply, found: &[Rc<Location>], limit: usize) -> Reply {
    let shown: Vec<Value> = found
        .iter()
        .take(limit)
        .map(|place| places::json(app.database(), place))
        .collect();
    reply.with("total", found.len()).with("matches", shown)
}

/// Ends the journey now: it waits for nothing and is never refused.
fn stop(app: &mut GoArrow, host: &mut Host<'_>, caller: &str) -> Reply {
    let mut dropped: Vec<&str> = app
        .control
        .begun
        .take()
        .map(|step| step.op())
        .into_iter()
        .collect();
    dropped.extend(app.control.drop_queue());
    app.control.last_error = None;
    let ended = app.end_journey(host, &format!("{caller} stopped it"));
    app.refresh_window(host);
    let reply = if ended {
        say(host, &format!("GoArrow: Navigation stopped by {caller}."));
        Reply::noticed("stopped")
    } else if dropped.is_empty() {
        Reply::noticed("there was no journey to stop")
    } else {
        Reply::noticed("stopped before it began")
    };
    if dropped.is_empty() {
        reply
    } else {
        reply.with("dropped", dropped)
    }
}

/// Queues what a tick must do; the refusal when it cannot be done.
fn queue(
    app: &mut GoArrow,
    host: &mut Host<'_>,
    request: Request,
    caller: &str,
) -> Result<Reply, Box<Reply>> {
    let refused = |why: String| Err(Box::new(Reply::refused(why)));
    if !Here::read(host).available {
        return refused(NOT_IN_WORLD.to_owned());
    }
    if app.control.queue.len() >= STEPS_AT_MOST {
        return refused("too many operations wait already; try again in a moment".to_owned());
    }
    let (step, reply) = match request {
        Request::Plan(goal) => {
            if let Some(why) = planning_refusal(app) {
                return refused(why);
            }
            let target = resolve(app, &goal)?;
            let reply = Reply::noticed(QUEUED).with("destination", target.json(app));
            (Step::Plan(target), reply)
        }
        Request::Go(goal) => {
            if let Some(why) = walking_refusal(app) {
                return refused(why);
            }
            let target = resolve(app, &goal)?;
            let mut reply = Reply::noticed(QUEUED).with("destination", target.json(app));
            if app.navigator().view().under_way {
                reply = reply.with("replaces", app.destination().target_name());
            }
            (Step::Go(target), reply)
        }
        Request::Resume => {
            if let Some(why) = resume_refusal(app) {
                return refused(why);
            }
            (Step::Resume, Reply::noticed(QUEUED))
        }
        Request::Block { step, note } => match step_to_block(app, step) {
            Ok(text) => {
                let reply = Reply::noticed(QUEUED)
                    .with("step", text.as_str())
                    .with("lasts", BLOCK_LASTS);
                (Step::Block(step - 1, text, note), reply)
            }
            Err(why) => return refused(why),
        },
        // Answered at once, not here.
        Request::Help | Request::Find { .. } | Request::Status | Request::Stop => {
            return Ok(report::help());
        }
    };
    app.control.last_error = None;
    app.control.queue.push_back(Asked {
        step,
        caller: caller.to_owned(),
    });
    Ok(reply)
}

/// Why no route is worked out to look at now: it would end the journey.
fn planning_refusal(app: &GoArrow) -> Option<String> {
    if app.navigator().view().under_way || app.control.journey_waits() {
        return Some("a journey is under way, and a plan would end it: stop it first".to_owned());
    }
    places_refusal(app)
}

fn walking_refusal(app: &GoArrow) -> Option<String> {
    if !app.settings().use_navigation_automation {
        return Some(
            "walking is switched off in GoArrow's settings (UseNavigationAutomation)".to_owned(),
        );
    }
    places_refusal(app)
}

fn resume_refusal(app: &GoArrow) -> Option<String> {
    if app.control.journey_waits() {
        return Some("a journey is about to begin already".to_owned());
    }
    if app.control.pending() == 0 {
        let view = app.navigator().view();
        if view.under_way {
            return Some("the journey goes on by itself; status says what it does".to_owned());
        }
        if !app.destination().has_destination() {
            return Some("there is no destination; use go".to_owned());
        }
        if view.has_arrived {
            return Some("the journey has arrived; use go for another".to_owned());
        }
    }
    walking_refusal(app)
}

/// The text of the route step to block, or why it cannot be.
fn step_to_block(app: &mut GoArrow, step: usize) -> Result<String, String> {
    if app.control.pending() > 0 {
        return Err(
            "operations are pending that may change the route; read status first".to_owned(),
        );
    }
    let steps: Vec<String> = app
        .destination()
        .current_route()
        .map(|route| route.steps().iter().map(ToString::to_string).collect())
        .unwrap_or_default();
    let Some(text) = steps.get(step - 1) else {
        return Err(match steps.len() {
            0 => "there is no route now; plan or go makes one".to_owned(),
            count => format!("there is no step {step}; the route has {count}"),
        });
    };
    if !app.finder().is_graph_built() {
        return Err("the network of routes is being built; try again in a moment".to_owned());
    }
    if app.is_stored_step(step - 1) {
        return Ok(text.clone());
    }
    let next = (step..steps.len()).find(|index| app.is_stored_step(*index));
    Err(format!(
        "step {step} ({text}) cannot be blocked: it is no link of GoArrow's network, which the walk from where the character stands often is not; {}",
        match next {
            Some(index) => format!(
                "the next that can be is step {} ({})",
                index + 1,
                steps[index]
            ),
            None => "no step after it can be either".to_owned(),
        }
    ))
}

impl Target {
    fn json(&self, app: &GoArrow) -> Value {
        match self {
            Self::Place(place) => places::json(app.database(), place),
            Self::Point(ns, ew) => places::point(*ns, *ew),
        }
    }
}

/// The place or point a goal names, or the refusal: there is none, or the
/// name fits several, which it lists.
fn resolve(app: &GoArrow, goal: &Goal) -> Result<Target, Box<Reply>> {
    let name = match goal {
        Goal::Point(ns, ew) => return Ok(Target::Point(*ns, *ew)),
        Goal::Named(name) => name,
    };
    match places::the_one(app.database(), name) {
        Found::Place(place) => Ok(Target::Place(place)),
        Found::Point(ns, ew) => Ok(Target::Point(ns, ew)),
        Found::Nothing if app.database().location_count() == 0 => {
            Err(Box::new(Reply::refused(no_places(app))))
        }
        Found::Nothing => Err(Box::new(Reply::refused(format!(
            "no place is called \"{}\"; find looks for a part of a name",
            wire::echo(name)
        )))),
        Found::Several(places) => Err(Box::new(with_matches(
            app,
            Reply::refused(format!(
                "\"{}\" fits {} places; ask again with the id of one",
                wire::echo(name),
                places.len()
            )),
            &places,
            wire::FOUND_AT_MOST,
        ))),
    }
}

/// Begins the step first in the queue, once the one before it is judged
/// and the character is out of portal space, and after a death at its
/// lifestone (the start of a tick).
pub(crate) fn run_next_step(app: &mut GoArrow, host: &mut Host<'_>) {
    if app.control.begun.is_some() {
        return;
    }
    let Some(asked) = app.control.queue.front() else {
        return;
    };
    let here = Here::read(host);
    if here.available && (here.portal_space || app.control.waits_for_lifestone(app.ticks())) {
        return;
    }
    // Whether a step can be blocked is read from the graph, which is built
    // over a few ticks.
    if matches!(asked.step, Step::Block(..)) && !app.finder().is_graph_built() {
        return;
    }
    let Some(asked) = app.control.queue.pop_front() else {
        return;
    };
    if !here.available {
        app.control.fail(asked.step.op(), LEFT_THE_WORLD);
        return;
    }
    // Setting a destination ends what is queued, as the player's does; the
    // steps after this one are not meant.
    let waiting = std::mem::take(&mut app.control.queue);
    let result = begin(app, host, &asked);
    app.control.queue = waiting;
    match result {
        Ok(()) => app.refresh_window(host),
        Err(why) => app.control.fail(asked.step.op(), &why),
    }
}

fn begin(app: &mut GoArrow, host: &mut Host<'_>, asked: &Asked) -> Result<(), String> {
    match &asked.step {
        Step::Plan(target) => {
            if app.navigator().view().under_way {
                return Err("a journey is under way, and a plan would end it".to_owned());
            }
            set_destination(app, host, target);
            app.control.forget_journey();
            app.queue_work(Work::Show);
        }
        Step::Go(target) => {
            set_destination(app, host, target);
            app.control.journey_begins(&asked.caller);
            app.queue_work(Work::Walk);
        }
        Step::Resume => {
            if !app.destination().has_destination() {
                return Err("there is no destination".to_owned());
            }
            app.route_from_here();
            app.control.journey_begins(&asked.caller);
            app.queue_work(Work::CarryOn);
        }
        Step::Block(index, text, note) => {
            let now = app
                .destination()
                .current_route()
                .and_then(|route| route.steps().get(*index))
                .map(ToString::to_string);
            if now.as_ref() != Some(text) {
                return Err("the route changed meanwhile; read status again".to_owned());
            }
            if !app.avoid_route_step(host, *index, note) {
                return Err("the step is no link of GoArrow's network".to_owned());
            }
            let why = note.split_whitespace().collect::<Vec<_>>().join(" ");
            say(
                host,
                &format!(
                    "GoArrow: {} keeps routes off '{text}' until the character logs off{}{why}",
                    asked.caller,
                    if why.is_empty() { "." } else { ": " }
                ),
            );
            return Ok(());
        }
    }
    app.control.begun = Some(asked.step.clone());
    Ok(())
}

impl ControlState {
    fn journey_begins(&mut self, caller: &str) {
        self.walks_on = true;
        self.started_by = Some(caller.to_owned());
        self.ended = None;
    }
}

/// Sets the destination as the player does, planned from where the
/// character stands.
fn set_destination(app: &mut GoArrow, host: &mut Host<'_>, target: &Target) {
    match target {
        Target::Place(place) => app.set_destination_location(host, place.clone()),
        Target::Point(ns, ew) => app.set_coordinate_destination(host, *ns, *ew, None),
    }
    app.route_from_here();
}

/// Why the journey does not go on, in the navigator's words: the newest.
fn failure(view: &NavView) -> Option<&str> {
    view.settled
        .as_deref()
        .filter(|reason| !reason.is_empty())
        .or(view.refusal.as_deref())
        .or(view.failure_reason.as_deref())
}

/// The end of a tick: the step begun is judged once its route is worked
/// out, and what changed is published.
pub(crate) fn end_of_tick(app: &mut GoArrow, host: &mut Host<'_>) {
    if let Some(step) = &app.control.begun {
        let op = step.op();
        let view = app.navigator().view();
        let (working, done) = if step.walks() {
            (app.is_work_queued(), view.under_way || view.has_arrived)
        } else {
            let has_route = app
                .destination()
                .current_route()
                .is_some_and(|route| route.step_count() > 0);
            (
                app.is_computing_route(),
                has_route || view.has_indoor_target,
            )
        };
        if !working {
            if done {
                app.control.begun = None;
            } else {
                let why = failure(view).unwrap_or("no route was found").to_owned();
                app.control.fail(op, &why);
            }
        }
    }
    report::follow(app, host);
}
