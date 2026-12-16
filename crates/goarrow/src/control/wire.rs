//! The control service's JSON: the operations and their members ([`OPS`]),
//! a request read strictly ([`read`]), and an answer ([`Reply`]).

use serde::Serialize;
use serde_json::{Map, Value};

/// One operation: its members, each with what it means, and what it does.
pub(super) struct Op {
    pub(super) name: &'static str,
    pub(super) members: &'static [(&'static str, &'static str)],
    pub(super) does: &'static str,
}

/// How far the map of Dereth reaches from its middle, map units.
const MAP_REACH: f64 = 102.0;

/// How many places `find` answers when the caller does not say, and at most.
const FOUND: usize = 10;
pub(super) const FOUND_AT_MOST: usize = 50;

/// The most characters of a name asked for, and of a note.
const TEXT_CHARS: usize = 200;

/// The most characters of the caller's own words an answer repeats.
const ECHO_CHARS: usize = 80;

const TO: (&str, &str) = (
    "to",
    "text: a place's name (any case), an id that find gave, or coordinates as the game shows them (\"42.1N, 33.6E\"). An id is tried first, then the whole name, then a part of it: a part that fits exactly one place means that place. A name that fits more than one place answers them as matches and does nothing: ask again with an id",
);
const NORTH_SOUTH: (&str, &str) = (
    "north_south",
    "map units, -102 to 102, north positive: instead of to, with east_west",
);
const EAST_WEST: (&str, &str) = (
    "east_west",
    "map units, -102 to 102, east positive: instead of to, with north_south",
);

/// Every operation, as `help` lists them.
pub(super) const OPS: [Op; 8] = [
    Op {
        name: "help",
        members: &[],
        does: "This text.",
    },
    Op {
        name: "find",
        members: &[
            ("name", "text: the name or a part of it, any case"),
            (
                "limit",
                "whole number, 1 to 50: how many at most; 10 when left out",
            ),
        ],
        does: "Places by name: matches [{id, name, kind, coordinates, north_south, east_west}] and total, how many there are. Those named exactly so come first, then those that begin with it, then those that contain it.",
    },
    Op {
        name: "plan",
        members: &[TO, NORTH_SOUTH, EAST_WEST],
        does: "Makes the place the destination and works out the route to it from where the character stands, without walking. Queued; status.route then has the steps and the length. Refused during a journey.",
    },
    Op {
        name: "go",
        members: &[TO, NORTH_SOUTH, EAST_WEST],
        does: "Plans the route and walks it to its end, portals and all. Queued. It starts where the character stands, and sets the From field of GoArrow's window back to that. It takes the place of a journey under way, the player's too. A portal as the destination is walked to but not used (touching it may take the character through), and a dungeon is walked to as far as its entrance.",
    },
    Op {
        name: "status",
        members: &[],
        does: "How the journey goes, whoever started it: state (see states), reason (text or null), state_seconds (how long in that state), destination or null, started_by (the plugin that asked, player, or null when no journey was asked for), step (the one under way or next, in words), steps_left and metres_left (what is left to walk, in straight lines, so the way is somewhat longer; both null without a route), route {steps [{step, does, metres}], walk_metres, portals, note} or null, can_resume, pending (queued operations not done yet) and last_error {op, text} or null: what went wrong with a queued operation since the last one was asked for. Steps are numbered from 1, the next one; a step that is done leaves the list.",
    },
    Op {
        name: "stop",
        members: &[],
        does: "Ends the journey at once, whoever started it, and drops everything queued. Never refused. The destination stays, for resume.",
    },
    Op {
        name: "resume",
        members: &[],
        does: "Goes on to the destination after a stop, a block, a death or when stuck: it plans again from where the character stands and tries what failed once more. Queued.",
    },
    Op {
        name: "block",
        members: &[
            (
                "step",
                "whole number from 1: the step's number in status.route",
            ),
            ("note", "text: why, shown to the player; may be left out"),
        ],
        does: "Keeps that link out of every route until the character logs off: for a portal that does not work or that this character may not use, or a walk that cannot be made. Nothing is saved, and there is no operation to take it back. A step that is no link of GoArrow's network, often the walk from where the character stands, is refused at once with the number of the next step that can be blocked. Ends the journey; resume then goes another way. Queued.",
    },
];

/// Where to go, as asked.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Goal {
    /// A place's name or id, or coordinates in words.
    Named(String),
    /// A point of the map: north-south, east-west.
    Point(f64, f64),
}

/// A request read.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Request {
    Help,
    Find { name: String, limit: usize },
    Plan(Goal),
    Go(Goal),
    Status,
    Stop,
    Resume,
    Block { step: usize, note: String },
}

/// The request in `payload`, or why it is refused.
pub(super) fn read(payload: &[u8]) -> Result<Request, String> {
    let value: Value = serde_json::from_slice(payload)
        .map_err(|error| format!("the request is not JSON in UTF-8: {error}"))?;
    let Value::Object(members) = value else {
        return Err("a request is a JSON object, such as {\"op\":\"help\"}".to_owned());
    };
    let name = match members.get("op") {
        None => return Err("a request needs op; {\"op\":\"help\"} lists them".to_owned()),
        Some(op) => op.as_str().ok_or("op is text")?,
    };
    let op = OPS.iter().find(|op| op.name == name).ok_or_else(|| {
        let known: Vec<&str> = OPS.iter().map(|op| op.name).collect();
        format!(
            "unknown op \"{}\"; there are {}",
            echo(name),
            known.join(", ")
        )
    })?;
    if let Some(member) = members
        .keys()
        .find(|member| *member != "op" && !op.members.iter().any(|(known, _)| known == member))
    {
        let known: Vec<&str> = op.members.iter().map(|(known, _)| *known).collect();
        return Err(format!(
            "unknown member \"{}\"; {name} takes {}",
            echo(member),
            if known.is_empty() {
                "none".to_owned()
            } else {
                known.join(", ")
            }
        ));
    }
    let members = Members {
        op: op.name,
        members: &members,
    };
    Ok(match op.name {
        "find" => Request::Find {
            name: members.needed_text("name")?,
            limit: members.whole("limit", FOUND_AT_MOST)?.unwrap_or(FOUND),
        },
        "plan" => Request::Plan(members.goal()?),
        "go" => Request::Go(members.goal()?),
        "status" => Request::Status,
        "stop" => Request::Stop,
        "resume" => Request::Resume,
        "block" => Request::Block {
            step: members
                .whole("step", usize::MAX)?
                .ok_or("block needs step")?,
            note: members.text("note")?.unwrap_or_default(),
        },
        _ => Request::Help,
    })
}

/// A request's members; one that is `null` counts as left out.
struct Members<'a> {
    op: &'a str,
    members: &'a Map<String, Value>,
}

impl Members<'_> {
    fn get(&self, name: &str) -> Option<&Value> {
        self.members.get(name).filter(|value| !value.is_null())
    }

    fn text(&self, name: &str) -> Result<Option<String>, String> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let text = value
            .as_str()
            .ok_or_else(|| format!("{name} is text"))?
            .trim();
        if text.chars().count() > TEXT_CHARS {
            return Err(format!("{name} is at most {TEXT_CHARS} characters"));
        }
        Ok((!text.is_empty()).then(|| text.to_owned()))
    }

    fn needed_text(&self, name: &str) -> Result<String, String> {
        self.text(name)?
            .ok_or_else(|| format!("{} needs {name}", self.op))
    }

    /// A whole number from 1 to `most`.
    fn whole(&self, name: &str, most: usize) -> Result<Option<usize>, String> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        value
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .filter(|number| (1..=most).contains(number))
            .map(Some)
            .ok_or_else(|| {
                if most == usize::MAX {
                    format!("{name} is a whole number from 1")
                } else {
                    format!("{name} is a whole number from 1 to {most}")
                }
            })
    }

    /// A map coordinate.
    fn map_units(&self, name: &str) -> Result<Option<f64>, String> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        value
            .as_f64()
            .filter(|number| number.abs() <= MAP_REACH)
            .map(Some)
            .ok_or_else(|| {
                format!("{name} is a number of map units from -{MAP_REACH} to {MAP_REACH}")
            })
    }

    fn goal(&self) -> Result<Goal, String> {
        let north_south = self.map_units("north_south")?;
        let east_west = self.map_units("east_west")?;
        match (self.text("to")?, north_south, east_west) {
            (Some(to), None, None) => Ok(Goal::Named(to)),
            (None, Some(ns), Some(ew)) => Ok(Goal::Point(ns, ew)),
            _ => Err(format!(
                "{} needs either to, or north_south and east_west",
                self.op
            )),
        }
    }
}

/// `text` as it is, or its first `chars` characters and an ellipsis.
pub(super) fn clip(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        None => text.to_owned(),
        Some((end, _)) => format!("{}\u{2026}", &text[..end]),
    }
}

/// The caller's own words, as an answer repeats them.
pub(super) fn echo(text: &str) -> String {
    clip(text, ECHO_CHARS)
}

/// An answer: `ok`, `notice`, then whatever the operation adds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Reply {
    ok: bool,
    notice: Option<String>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl Reply {
    fn new(ok: bool, notice: Option<String>) -> Self {
        Self {
            ok,
            notice,
            rest: Map::new(),
        }
    }

    /// Done, with nothing to say.
    pub(super) fn ok() -> Self {
        Self::new(true, None)
    }

    /// Done, with a word on it.
    pub(super) fn noticed(notice: impl Into<String>) -> Self {
        Self::new(true, Some(notice.into()))
    }

    /// Not done, and why.
    pub(super) fn refused(why: impl Into<String>) -> Self {
        Self::new(false, Some(why.into()))
    }

    /// With one more member.
    pub(super) fn with(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.rest.insert(name.to_owned(), value.into());
        self
    }

    /// The answer's bytes; one longer than a service may answer says so
    /// instead.
    pub(super) fn bytes(&self) -> Vec<u8> {
        match serde_json::to_vec(self) {
            Ok(bytes) if bytes.len() <= openac_plugin::services::MAX_PAYLOAD => bytes,
            _ => {
                br#"{"ok":false,"notice":"the answer is too long to send; ask for less"}"#.to_vec()
            }
        }
    }
}
