//! The control service, `openac.goarrow/control`: what another plugin or
//! an AI agent asks of GoArrow, and how a journey ends. Not a port: the C#
//! plugin has no such service.

mod common;

use ac_plugin_abi::callback::{Callback, CallbackAnswer};
use ac_plugin_abi::navigation::{GoToState, NavigationStatus};
use ac_plugin_abi::services::{MAX_PAYLOAD, ServiceRequest};
use ac_plugin_abi::world::{ObjectClass, PortalTransition, Position, WorldObject, capabilities};
use ac_plugin_abi::{Wire, calls};
use common::{ATLAS_XML, Harness, ROUTES_XML};
use goarrow::GoArrow;
use goarrow::data::CORRECTIONS_KEY;
use openac_plugin::testing::FakeHost;
use openac_plugin::{Event, Import};
use serde_json::{Value, json};

const AGENT: &str = "openac.agent";
const CACHE: &str = "data/warcry-atlas.xml";

/// Places to tell apart: two of one name, one in two others' names, and a
/// retired one.
const NAMES_XML: &str = r#"<locations>
  <loc name="Old Sawato Road" type="Landmark" NS="10" EW="10" />
  <loc name="Sawato Portal" type="TownPortal" NS="11" EW="11" exitNS="0" exitEW="50" />
  <loc name="Sawato" type="Town" NS="-28.6" EW="59.1" />
  <loc name="Olthoi Nest" type="Dungeon" NS="1" EW="1" />
  <loc name="Olthoi Nest" type="Dungeon" NS="2" EW="-3.25" />
  <loc name="Sawato Ruin" type="Landmark" NS="12" EW="12" retired="true" />
</locations>"#;

/// GoArrow with the places of `xml`, standing at 0N 0E in a client that
/// walks.
fn with_places(xml: &str) -> Harness {
    let mut h = Harness::new(|sim| {
        sim.storage
            .insert("GoArrow/routes.xml".to_owned(), xml.to_owned());
        sim.stand(0.0, 0.0, 0.0);
        sim.walk_answer = Some(NavigationStatus::Accepted);
    });
    h.sim.fake.set_reply::<calls::StatusPublish>(&true);
    h.go("file routes.xml");
    h.settle();
    h.sim.fake.posted.clear();
    h
}

/// [`with_places`] of two portals to End.
fn traveller() -> Harness {
    with_places(ROUTES_XML)
}

/// Sends a request as the client does for an agent: the answer.
fn ask(h: &mut Harness, request: &Value) -> Value {
    let handle = *h
        .sim
        .fake
        .services
        .iter()
        .find(|(_, service)| service.name == "control")
        .expect("the service")
        .0;
    let callback = Callback::ServiceRequest(ServiceRequest {
        handle,
        caller_id: AGENT.to_owned(),
        payload: request.to_string().into_bytes(),
    });
    match h.with_host(|plugin, host| openac_plugin::Plugin::callback(plugin, host, callback)) {
        CallbackAnswer::Service(Ok(reply)) => {
            assert!(reply.len() <= MAX_PAYLOAD);
            serde_json::from_slice(&reply).expect("JSON")
        }
        other => panic!("{request}: {other:?}"),
    }
}

/// [`ask`], for a request that must be taken.
fn done(h: &mut Harness, request: Value) -> Value {
    let answer = ask(h, &request);
    assert_eq!(answer["ok"], true, "{request}: {answer}");
    answer
}

/// [`ask`], for a request that must be refused: why.
fn refused(h: &mut Harness, request: Value) -> String {
    let answer = ask(h, &request);
    assert_eq!(answer["ok"], false, "{request}: {answer}");
    answer["notice"].as_str().expect("a reason").to_owned()
}

fn status(h: &mut Harness) -> Value {
    done(h, json!({"op": "status"}))
}

fn state(h: &mut Harness) -> String {
    status(h)["state"].as_str().expect("a state").to_owned()
}

/// The client's word on the walk under way, then a tick.
fn report(h: &mut Harness, state: GoToState, reason: Option<&str>) {
    h.sim.report.state = state;
    h.sim.report.reason = reason.map(str::to_owned);
    h.sim.report.revision += 1;
    let report = h.sim.report.clone();
    h.send(Event::NavigationChanged(report));
    h.tick();
}

/// A finished trip through portal space.
fn transition() -> Event {
    Event::PortalTransition(PortalTransition {
        revision: 1,
        generation: 1,
        is_completed: true,
        kind: 2,
        ..PortalTransition::default()
    })
}

/// On the way to End, the first leg to Portal A under way.
fn under_way() -> Harness {
    let mut h = traveller();
    done(&mut h, json!({"op": "go", "to": "End"}));
    h.settle();
    assert_eq!(h.sim.walks, [(0.0, 1.0)]);
    assert_eq!(state(&mut h), "walking");
    h
}

/// Portal A as the client sees it, where the data has it.
fn portal_a() -> WorldObject {
    WorldObject {
        object_id: 7,
        name: "Portal A".to_owned(),
        object_class: ObjectClass::Portal,
        capabilities: capabilities::PORTAL | capabilities::INTERACTABLE,
        position: Some(Position {
            cell_id: 0x7D64_0001,
            north_south: 0.0,
            east_west: 1.0,
            is_outdoor: true,
            ..Position::default()
        }),
        ..WorldObject::default()
    }
}

/// At Portal A, which is being used.
fn at_the_portal() -> Harness {
    let mut h = under_way();
    h.sim.objects = vec![portal_a()];
    h.sim.stand(0.0, 1.0, 0.0);
    report(&mut h, GoToState::Arrived, None);
    assert_eq!(h.sim.used, [7]);
    h
}

// ---- The service and its requests. ----

#[test]
fn the_service_answers_another_plugin_through_the_client() {
    let mut host = FakeHost::new("openac.goarrow");
    let mut plugin = GoArrow::default();
    host.enable(&mut plugin).expect("enabled");
    let mut ask = |request: &str| -> Value {
        let reply = host
            .request_service(&mut plugin, "control", AGENT, request.as_bytes())
            .expect("an answer");
        serde_json::from_slice(&reply).expect("JSON")
    };
    let help = ask(r#"{"op":"help"}"#);
    assert_eq!(help["ok"], true);
    assert_eq!(help["notice"], Value::Null);
    let ops: Vec<&str> = help["ops"]
        .as_array()
        .expect("the operations")
        .iter()
        .map(|op| op["op"].as_str().expect("a name"))
        .collect();
    // No operation for a chat or command line, the download address or a
    // file.
    assert_eq!(
        ops,
        [
            "help", "find", "plan", "go", "status", "stop", "resume", "block"
        ]
    );
    // What a caller that cannot see the game has to know, where it is told.
    let op = |name: &str| -> String {
        help["ops"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["op"] == name)
            .unwrap()
            .to_string()
    };
    let about = |subject: &str| help["about"][subject].as_str().unwrap().to_owned();
    for (told, facts) in [
        (
            about("asking"),
            vec![
                "\"on the next tick\"",
                "ask status",
                "last_error",
                "drops those queued",
            ],
        ),
        (
            about("units"),
            vec![
                "north and east are positive",
                "One map unit is 240 metres",
                "in metres",
            ],
        ),
        (
            about("monsters"),
            vec![
                "neither fights nor avoids",
                "acdream.mosstank/control",
                "the walk waits",
            ],
        ),
        (
            about("stuck"),
            vec![
                "12 detours",
                "resume plans again",
                "block that step",
                "names the next step that can be",
                "level, quest",
                "inside a building",
                "direct walk",
                "until the character logs off",
            ],
        ),
        (
            about("ends"),
            vec![
                "dies or leaves the world",
                "relogin nothing walks on by itself",
            ],
        ),
        (
            about("limits"),
            vec!["no chat or command line", "a file you name"],
        ),
        (
            op("go"),
            vec![
                "An id is tried first",
                "fits exactly one place means that place",
                "answers them as matches and does nothing",
                "From field",
                "the player's too",
                "not used",
            ],
        ),
        (
            op("plan"),
            vec!["without walking", "Refused during a journey"],
        ),
        (op("stop"), vec!["Never refused", "whoever started it"]),
        (
            op("block"),
            vec![
                "until the character logs off",
                "Nothing is saved",
                "refused at once with the number of the next step",
                "Ends the journey",
            ],
        ),
        (
            help["states"]["stopped"].to_string(),
            vec!["does not go on by itself"],
        ),
    ] {
        for fact in facts {
            assert!(told.contains(fact), "help does not say {fact}: {told}");
        }
    }
    for state in [
        "idle",
        "planning",
        "walking",
        "waiting",
        "interacting",
        "arrived",
        "stuck",
        "stopped",
    ] {
        assert!(help["states"][state].is_string(), "{state}");
    }
    assert_eq!(
        ask(r#"{"op":"go","to":"x"}"#)["notice"],
        "no character is in the world"
    );
    assert!(
        ask("{\"op\":")["notice"]
            .as_str()
            .unwrap()
            .contains("not JSON")
    );
}

#[test]
fn a_request_it_does_not_know_is_refused_by_name() {
    let mut h = traveller();
    for (request, why) in [
        (json!([1]), "JSON object"),
        (json!({}), "needs op"),
        (json!({"op": 3}), "op is text"),
        (json!({"op": "update"}), "unknown op \"update\""),
        (json!({"op": "url", "url": "x"}), "unknown op \"url\""),
        (
            json!({"op": "stop", "now": true}),
            "unknown member \"now\"; stop takes none",
        ),
        (
            json!({"op": "go", "to": "End", "speed": 2}),
            "unknown member \"speed\"; go takes to, north_south, east_west",
        ),
        (json!({"op": "go"}), "either to, or north_south"),
        (
            json!({"op": "go", "to": "End", "north_south": 1, "east_west": 1}),
            "either to, or north_south",
        ),
        (
            json!({"op": "go", "north_south": 1}),
            "either to, or north_south",
        ),
        (
            json!({"op": "go", "north_south": 400, "east_west": 1}),
            "from -102 to 102",
        ),
        (json!({"op": "find"}), "find needs name"),
        (json!({"op": "find", "name": "x", "limit": 0}), "1 to 50"),
        (
            json!({"op": "find", "name": "x".repeat(201)}),
            "at most 200",
        ),
        (json!({"op": "block"}), "needs step"),
        (json!({"op": "block", "step": 1.5}), "whole number"),
    ] {
        let notice = refused(&mut h, request.clone());
        assert!(notice.contains(why), "{request}: {notice}");
    }
    h.settle();
    assert!(h.sim.walks.is_empty());
    assert!(!h.plugin.destination().has_destination());
}

// ---- Places. ----

#[test]
fn find_gives_exact_names_first() {
    let mut h = with_places(NAMES_XML);
    let answer = done(&mut h, json!({"op": "find", "name": "sawato"}));
    let names: Vec<&str> = answer["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|place| place["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Sawato", "Sawato Portal", "Old Sawato Road"]);
    assert_eq!(answer["total"], 3);
    let town = &answer["matches"][0];
    assert_eq!(town["kind"], "Town");
    assert_eq!(town["coordinates"], "28.6S, 59.1E");
    assert_eq!(town["north_south"], -28.6);
    assert_eq!(town["east_west"], 59.1);

    let one = done(&mut h, json!({"op": "find", "name": "sawato", "limit": 1}));
    assert_eq!(one["matches"].as_array().unwrap().len(), 1);
    assert_eq!(one["total"], 3);

    let none = done(&mut h, json!({"op": "find", "name": "Atlantis"}));
    assert_eq!(none["total"], 0);
    assert_eq!(none["notice"], "no place has that in its name");
}

#[test]
fn a_name_that_fits_several_places_goes_nowhere_until_an_id_says_which() {
    let mut h = with_places(NAMES_XML);
    for op in ["go", "plan"] {
        // Two places of that very name.
        let answer = ask(&mut h, &json!({"op": op, "to": "olthoi nest"}));
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["matches"].as_array().unwrap().len(), 2);
        // Three names that contain it, none of them that name.
        let answer = ask(&mut h, &json!({"op": op, "to": "awat"}));
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["total"], 3);
    }
    h.settle();
    assert!(!h.plugin.destination().has_destination());
    assert!(h.sim.walks.is_empty());
    assert_eq!(status(&mut h)["pending"], 0);

    let found = done(&mut h, json!({"op": "find", "name": "olthoi nest"}));
    let ids: Vec<Value> = found["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|place| place["id"].clone())
        .collect();
    assert_ne!(ids[0], ids[1]);
    for (id, at) in ids.iter().zip([(1.0, 1.0), (2.0, -3.25)]) {
        // The data read again gives the same ids.
        h.go("file routes.xml");
        h.settle();
        done(&mut h, json!({"op": "plan", "to": id}));
        h.settle();
        let target = h.plugin.destination().target().expect("a destination");
        assert_eq!((target.coords.ns, target.coords.ew), at, "{id}");
        assert_eq!(status(&mut h)["destination"]["id"], *id);
    }
    // The one place of that very name, though others contain it.
    done(&mut h, json!({"op": "go", "to": "SAWATO"}));
    h.settle();
    assert_eq!(status(&mut h)["destination"]["coordinates"], "28.6S, 59.1E");
    assert!(refused(&mut h, json!({"op": "go", "to": "#x0"})).contains("no place"));
}

#[test]
fn the_number_in_the_data_names_a_place_when_no_other_has_it() {
    let twice = ATLAS_XML.replace("<id>5</id>", "<id>4</id>");
    let mut h = Harness::new(|sim| {
        sim.storage.insert(CACHE.to_owned(), twice);
        sim.stand(0.0, 0.0, 0.0);
    });
    let id = |h: &mut Harness, name: &str| {
        done(h, json!({"op": "find", "name": name}))["matches"][0]["id"].clone()
    };
    assert_eq!(id(&mut h, "Rithwic"), "#2");
    let lifestone = id(&mut h, "Holtburg Lifestone");
    let healer = id(&mut h, "Holtburg Healer");
    assert_ne!(lifestone, healer);
    assert!(refused(&mut h, json!({"op": "go", "to": "#4"})).contains("no place"));
    for (id, name) in [(healer, "Holtburg Healer"), (json!("#2"), "Rithwic")] {
        done(&mut h, json!({"op": "plan", "to": id}));
        h.settle();
        assert_eq!(h.plugin.destination().target_name(), name);
    }
}

#[test]
fn an_id_comes_before_a_name_and_a_part_of_one_name_means_it() {
    let xml = ATLAS_XML.replace("Holtburg Healer", "#2");
    let mut h = Harness::new(|sim| {
        sim.storage.insert(CACHE.to_owned(), xml);
        sim.stand(0.0, 0.0, 0.0);
    });
    let answer = done(&mut h, json!({"op": "plan", "to": "#2"}));
    assert_eq!(answer["destination"]["name"], "Rithwic");
    let answer = done(&mut h, json!({"op": "plan", "to": "lifest"}));
    assert_eq!(answer["destination"]["name"], "Holtburg Lifestone");
}

#[test]
fn coordinates_go_to_a_point_of_the_map() {
    let mut h = traveller();
    done(
        &mut h,
        json!({"op": "go", "north_south": -1.5, "east_west": 0.25}),
    );
    h.settle();
    assert_eq!(h.sim.walks, [(-1.5, 0.25)]);
    let now = status(&mut h);
    assert_eq!(now["destination"]["coordinates"], "1.50S, 0.25E");
    assert_eq!(now["destination"]["id"], Value::Null);
    done(&mut h, json!({"op": "go", "to": "0.5N 0.1W"}));
    h.settle();
    assert_eq!(h.sim.walks.last(), Some(&(0.5, -0.1)));
}

#[test]
fn places_not_read_yet_or_not_there_are_said_so() {
    let mut h = Harness::new(|sim| sim.stand(0.0, 0.0, 0.0));
    let nothing = refused(&mut h, json!({"op": "go", "to": "Holtburg"}));
    assert!(nothing.contains("no places"), "{nothing}");

    let mut sim = common::Sim::new();
    sim.storage.insert(CACHE.to_owned(), ATLAS_XML.to_owned());
    sim.stand(0.0, 0.0, 0.0);
    let mut h = Harness {
        sim,
        plugin: GoArrow::default(),
    };
    h.enable();
    for request in [
        json!({"op": "find", "name": "x"}),
        json!({"op": "go", "to": "Holtburg"}),
        json!({"op": "plan", "north_south": 1, "east_west": 1}),
    ] {
        assert!(refused(&mut h, request).contains("still reading its places"));
    }
}

// ---- Plan and go. ----

#[test]
fn plan_shows_the_route_and_its_length_without_walking() {
    let mut h = traveller();
    let answer = done(&mut h, json!({"op": "plan", "to": "End"}));
    assert_eq!(answer["notice"], "on the next tick");
    assert_eq!(answer["destination"]["name"], "End");
    assert_eq!(state(&mut h), "planning");
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "idle", "{now}");
    assert_eq!(now["reason"], "Route ready");
    assert_eq!(now["started_by"], Value::Null);
    assert_eq!(now["steps_left"], 3);
    assert_eq!(now["metres_left"], 480.0);
    assert_eq!(
        now["route"],
        json!({
            "steps": [
                {"step": 1, "does": "Walk: Portal A (240 m)", "metres": 240.0},
                {"step": 2, "does": "Portal: Portal A", "metres": null},
                {"step": 3, "does": "Walk: End (240 m)", "metres": 240.0},
            ],
            "walk_metres": 480.0,
            "portals": 1,
            "note": null,
        })
    );
    assert!(h.sim.walks.is_empty());
}

#[test]
fn plan_does_not_walk_when_the_player_has_go_walk() {
    let mut h = traveller();
    h.check("SetAutoNavigate", true);
    done(&mut h, json!({"op": "plan", "to": "End"}));
    h.settle();
    assert_eq!(status(&mut h)["steps_left"], 3);
    assert!(h.sim.walks.is_empty());
}

#[test]
fn plan_leaves_a_journey_alone() {
    let mut h = under_way();
    let why = refused(&mut h, json!({"op": "plan", "to": "Portal B"}));
    assert!(why.contains("stop it first"), "{why}");
    h.settle();
    assert_eq!(h.plugin.destination().target_name(), "End");
    assert_eq!(state(&mut h), "walking");
}

#[test]
fn go_walks_whatever_walk_it_says_and_leaves_that_setting_alone() {
    let mut h = traveller();
    assert!(!h.plugin.settings().auto_navigate);
    let answer = done(&mut h, json!({"op": "go", "to": "End"}));
    assert_eq!(answer["notice"], "on the next tick");
    assert!(h.sim.walks.is_empty(), "the answer does not start a walk");
    assert_eq!(status(&mut h)["pending"], 1);
    h.settle();
    assert_eq!(h.sim.walks, [(0.0, 1.0)]);
    let now = status(&mut h);
    assert_eq!(now["state"], "walking");
    assert_eq!(now["started_by"], AGENT);
    assert_eq!(now["step"], "Walk: Portal A (240 m)");
    assert_eq!(now["steps_left"], 3);
    assert_eq!(now["pending"], 0);
    assert_eq!(now["last_error"], Value::Null);
    // What is left follows the character.
    h.sim.stand(0.0, 0.5, 0.0);
    h.tick();
    assert_eq!(status(&mut h)["metres_left"], 360.0);
    assert!(!h.saved().auto_navigate);
    assert!(h.sim.fake.submitted.is_empty());
}

#[test]
fn go_is_refused_while_the_settings_allow_no_walking() {
    let mut h = traveller();
    h.with_host(|app, host| {
        app.update_settings(host, |s| s.use_navigation_automation = false);
    });
    let why = refused(&mut h, json!({"op": "go", "to": "End"}));
    assert!(why.contains("UseNavigationAutomation"), "{why}");
}

#[test]
fn go_starts_from_the_character_whatever_from_says() {
    let mut h = traveller();
    h.type_text("SubmitFrom", "Portal B");
    assert!(h.plugin.route_from().is_some());
    done(&mut h, json!({"op": "go", "to": "End"}));
    h.settle();
    assert_eq!(h.sim.walks, [(0.0, 1.0)]);
    assert!(h.plugin.route_from().is_none());
    h.click("ShowRoute");
    assert_eq!(h.text("FromText"), "Where I stand");
}

#[test]
fn go_takes_the_place_of_the_journey_under_way() {
    let mut h = under_way();
    let answer = done(&mut h, json!({"op": "go", "to": "Portal B"}));
    assert_eq!(answer["replaces"], "End");
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "walking");
    assert_eq!(now["destination"]["name"], "Portal B");
    assert_eq!(h.sim.walks.last(), Some(&(0.0, 2.0)));
}

#[test]
fn a_step_waits_in_portal_space() {
    let mut h = traveller();
    h.sim.snapshot.is_portal_space = true;
    done(&mut h, json!({"op": "go", "to": "End"}));
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "planning");
    assert_eq!(now["reason"], "Waiting to leave portal space.");
    h.sim.snapshot.is_portal_space = false;
    h.settle();
    assert_eq!(state(&mut h), "walking");
}

// ---- The journey's states. ----

#[test]
fn a_walk_that_is_held_waits_and_says_for_what() {
    let mut h = under_way();
    let held = "waiting: the character is attacking";
    report(&mut h, GoToState::Waiting, Some(held));
    let now = status(&mut h);
    assert_eq!(now["state"], "waiting");
    assert_eq!(now["reason"], held);
    assert_eq!(now["can_resume"], false);
    let why = refused(&mut h, json!({"op": "resume"}));
    assert!(why.contains("by itself"), "{why}");
    for _ in 0..67 {
        h.tick();
    }
    assert_eq!(status(&mut h)["state_seconds"], 1);
    report(&mut h, GoToState::Walking, None);
    let now = status(&mut h);
    assert_eq!(now["state"], "walking");
    assert_eq!(now["state_seconds"], 0);
}

#[test]
fn a_portal_is_used_and_the_journey_arrives() {
    let mut h = at_the_portal();
    let now = status(&mut h);
    assert_eq!(now["state"], "interacting", "{now}");
    assert_eq!(now["step"], "Portal: Portal A");
    assert_eq!(now["steps_left"], 2);

    h.sim.stand(0.0, 99.0, 0.0);
    h.send(transition());
    h.tick();
    assert_eq!(state(&mut h), "walking");
    h.sim.stand(0.0, 100.0, 0.0);
    report(&mut h, GoToState::Arrived, None);
    let now = status(&mut h);
    assert_eq!(now["state"], "arrived", "{now}");
    assert_eq!(now["steps_left"], 0);
    assert_eq!(now["metres_left"], 0.0);
    assert!(refused(&mut h, json!({"op": "resume"})).contains("arrived"));
}

#[test]
fn a_closed_door_is_opened_and_named() {
    let mut h = under_way();
    let mut door = portal_a();
    door.name = "Gate".to_owned();
    door.object_class = ObjectClass::Door;
    door.capabilities = capabilities::INTERACTABLE;
    h.sim.objects = vec![door];
    h.sim.report.blocked_by_object_id = 7;
    report(&mut h, GoToState::Blocked, Some("something is in the way"));
    let now = status(&mut h);
    assert_eq!(now["state"], "interacting", "{now}");
    assert_eq!(now["reason"], "Waiting for door 'Gate' to open.");
    assert_eq!(now["can_resume"], false);
}

#[test]
fn the_newest_reason_is_told() {
    let mut h = under_way();
    report(&mut h, GoToState::NoRoute, Some("a wall is in the way"));
    h.sim.walk_answer = Some(NavigationStatus::Held);
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "stuck");
    let why = now["reason"].as_str().unwrap();
    assert!(why.contains("was Held"), "{why}");
    h.sim.walk_answer = Some(NavigationStatus::Accepted);
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    report(&mut h, GoToState::NoRoute, Some("a river is in the way"));
    assert_eq!(status(&mut h)["reason"], "a river is in the way");
}

#[test]
fn a_walk_without_a_way_is_stuck_and_resume_tries_again() {
    let mut h = under_way();
    report(&mut h, GoToState::NoRoute, Some("a wall is in the way"));
    let now = status(&mut h);
    assert_eq!(now["state"], "stuck");
    assert_eq!(now["reason"], "a wall is in the way");
    assert_eq!(now["can_resume"], true);
    h.settle();
    assert_eq!(h.sim.walks.len(), 1, "it does not go on by itself");
    // The route it got stuck on stays to be read, and blocked, though the
    // character moves.
    h.sim.stand(0.0, 0.3, 0.0);
    h.settle();
    assert_eq!(
        status(&mut h)["route"]["steps"][0]["does"],
        "Walk: Portal A (240 m)"
    );
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert_eq!(h.sim.walks.len(), 2);
    assert_eq!(state(&mut h), "walking");
}

#[test]
fn a_walk_the_client_refuses_is_stuck_and_says_why() {
    let mut h = traveller();
    h.sim.walk_answer = Some(NavigationStatus::Held);
    done(&mut h, json!({"op": "go", "to": "End"}));
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "stuck", "{now}");
    assert_eq!(
        now["reason"],
        "Navigation request was Held. Another plugin's or the player's walk is under way."
    );
    assert_eq!(now["last_error"]["op"], "go");
    assert_eq!(now["last_error"]["text"], now["reason"]);
}

// The player's Resume takes a portal it could not tell apart for used by
// hand; the service's caller cannot have used it unseen.
#[test]
fn a_portal_it_cannot_find_is_stuck_and_resume_does_not_take_it_for_used() {
    let mut h = under_way();
    h.sim.stand(0.0, 1.0, 0.0);
    report(&mut h, GoToState::Arrived, None);
    let now = status(&mut h);
    assert_eq!(now["state"], "stuck", "{now}");
    let why = now["reason"].as_str().unwrap();
    assert!(
        why.contains("Could not identify portal 'Portal A'"),
        "{why}"
    );
    h.sim.objects = vec![portal_a()];
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert!(
        !h.sim.walks.contains(&(0.0, 100.0)),
        "it walks on as if the portal were behind it: {:?}",
        h.sim.walks
    );
    let now = status(&mut h);
    assert!(
        now["route"].to_string().contains("Portal: Portal A"),
        "{now}"
    );
    assert_ne!(now["state"], "stuck");
}

/// The character goes elsewhere some other way: through a portal, to
/// another landblock, and out of doors.
fn moves_about(h: &mut Harness) {
    h.sim.stand_indoors(0x01AB_0105, 0.0, 50.0);
    h.settle();
    h.sim.snapshot.is_portal_space = true;
    h.settle();
    h.sim.stand(0.0, 98.0, 0.0);
    h.sim.snapshot.position.cell_id = 0x9D8F_0001;
    h.send(transition());
    h.settle();
    h.sim.objects = vec![portal_a()];
    h.sim.stand(0.0, 0.9, 0.0);
    h.settle();
}

#[test]
fn a_journey_stuck_at_a_portal_is_not_set_going_by_another() {
    let mut h = under_way();
    h.sim.stand(0.0, 1.0, 0.0);
    report(&mut h, GoToState::Arrived, None);
    let before = status(&mut h);
    assert_eq!(before["state"], "stuck", "{before}");
    moves_about(&mut h);
    assert_eq!(h.sim.walks.len(), 1, "it walks on: {:?}", h.sim.walks);
    assert!(h.sim.walked_to.is_empty() && h.sim.used.is_empty());
    let now = status(&mut h);
    assert_eq!(now["state"], "stuck");
    assert_eq!(now["reason"], before["reason"]);
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert_eq!(state(&mut h), "walking");
}

#[test]
fn a_journey_that_ended_indoors_is_not_set_going_out_of_doors() {
    for (end, state_then) in [
        (GoToState::Interrupted, "stopped"),
        (GoToState::NoRoute, "stuck"),
    ] {
        let mut h = under_way();
        h.sim.stand_indoors(0x01AB_0105, 0.0, 1.0);
        h.tick();
        report(&mut h, end, Some("as the client says"));
        assert_eq!(state(&mut h), state_then);
        let walks = h.sim.walks.len() + h.sim.walked_to.len();
        moves_about(&mut h);
        assert_eq!(h.sim.walks.len() + h.sim.walked_to.len(), walks, "{end:?}");
        assert!(h.sim.used.is_empty());
        let now = status(&mut h);
        assert_eq!(now["state"], state_then);
        assert_eq!(now["reason"], "as the client says");
    }
}

/// A journey of the player's to End, waiting at Portal A, which the client
/// does not show.
fn player_at_a_missing_portal() -> Harness {
    let mut h = traveller();
    h.check("SetAutoNavigate", true);
    h.go("to End");
    h.settle();
    h.click("GoStop");
    h.settle();
    h.sim.stand(0.0, 1.0, 0.0);
    report(&mut h, GoToState::Arrived, None);
    assert_eq!(state(&mut h), "stuck");
    h
}

// The player is told to take the portal by hand, and it walks on then.
#[test]
fn a_journey_of_the_player_still_goes_on_after_a_portal_taken_by_hand() {
    let mut h = player_at_a_missing_portal();
    h.sim.stand(0.0, 99.0, 0.0);
    h.sim.snapshot.position.cell_id = 0x9D8F_0001;
    h.send(transition());
    h.settle();
    assert_eq!(h.sim.walks.last(), Some(&(0.0, 100.0)));
}

#[test]
fn resume_does_not_take_the_player_s_portal_for_used_either() {
    let mut h = player_at_a_missing_portal();
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert!(!h.sim.walks.contains(&(0.0, 100.0)), "{:?}", h.sim.walks);
    // Nor for one that led to where the character stands.
    let now = status(&mut h);
    assert!(
        now["route"].to_string().contains("Portal: Portal A"),
        "{now}"
    );
}

#[test]
fn the_player_moving_the_character_stops_the_journey() {
    for (ended, reason) in [
        (GoToState::Interrupted, "the player moved the character"),
        (GoToState::Stopped, "stopped"),
    ] {
        let mut h = under_way();
        report(&mut h, ended, Some(reason));
        let now = status(&mut h);
        assert_eq!(now["state"], "stopped", "{now}");
        assert_eq!(now["reason"], reason);
        h.settle();
        assert_eq!(h.sim.walks.len(), 1);
    }
    // Another walk: the player's, or another plugin's.
    let mut h = under_way();
    h.sim.report.sequence += 1;
    h.sim.report.owner = Some("player".to_owned());
    report(&mut h, GoToState::Walking, None);
    let now = status(&mut h);
    assert_eq!(now["state"], "stopped");
    assert_eq!(now["reason"], "Another walk took over.");
}

// ---- Stop, and whose journey it is. ----

#[test]
fn stop_ends_the_journey_at_once_and_is_never_refused() {
    let mut h = under_way();
    assert_eq!(status(&mut h)["state_seconds"], 1);
    let answer = done(&mut h, json!({"op": "stop"}));
    assert_eq!(answer["notice"], "stopped");
    assert_eq!(h.sim.report.state, GoToState::Stopped);
    let now = status(&mut h);
    assert_eq!(now["state"], "stopped");
    assert_eq!(now["state_seconds"], 0);
    assert_eq!(now["reason"], "openac.agent stopped it");
    assert_eq!(now["destination"]["name"], "End");
    h.settle();
    assert_eq!(h.sim.walks.len(), 1);

    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert_eq!(h.sim.walks.len(), 2);
    assert_eq!(state(&mut h), "walking");

    // Nothing to stop, and no character in the world.
    done(&mut h, json!({"op": "stop"}));
    h.sim.snapshot.is_available = false;
    let answer = done(&mut h, json!({"op": "stop"}));
    assert_eq!(answer["notice"], "there was no journey to stop");
}

#[test]
fn stop_drops_what_is_queued() {
    let mut h = traveller();
    done(&mut h, json!({"op": "plan", "to": "Portal B"}));
    done(&mut h, json!({"op": "go", "to": "End"}));
    let answer = done(&mut h, json!({"op": "stop"}));
    assert_eq!(answer["dropped"], json!(["plan", "go"]));
    h.settle();
    assert!(h.sim.walks.is_empty());
    assert!(!h.plugin.destination().has_destination());
    let now = status(&mut h);
    assert_eq!(now["pending"], 0);
    assert_eq!(now["last_error"], Value::Null);
}

#[test]
fn what_the_player_does_ends_the_journey_of_the_service() {
    let mut h = under_way();
    h.go("stop");
    let now = status(&mut h);
    assert_eq!(now["state"], "stopped");
    assert_eq!(now["reason"], "the player stopped it");
    h.settle();
    assert_eq!(h.sim.walks.len(), 1);

    // Queued and not begun.
    done(&mut h, json!({"op": "resume"}));
    h.go("stop");
    h.settle();
    assert_eq!(h.sim.walks.len(), 1);
    assert_eq!(status(&mut h)["last_error"]["op"], "resume");

    // Another destination does too.
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    h.go("Portal B");
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "stopped");
    assert_eq!(now["reason"], "another destination was chosen");
    assert_eq!(h.sim.walks.len(), 2);
}

// "Walk it" is off: the player's own Resume would do nothing.
#[test]
fn the_player_can_resume_a_stuck_journey_of_the_service() {
    let mut h = under_way();
    report(&mut h, GoToState::NoRoute, Some("a wall is in the way"));
    h.go("resume");
    h.settle();
    assert_eq!(h.sim.walks.len(), 2);
    let now = status(&mut h);
    assert_eq!(now["state"], "walking");
    assert_eq!(now["started_by"], AGENT);
}

#[test]
fn a_journey_of_the_player_shows_and_can_be_stopped() {
    let mut h = traveller();
    h.check("SetAutoNavigate", true);
    // Go without a destination is no journey.
    h.click("GoStop");
    h.settle();
    assert_eq!(state(&mut h), "idle");
    h.go("to End");
    h.settle();
    assert_eq!(state(&mut h), "idle");
    h.click("GoStop");
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "walking");
    assert_eq!(now["started_by"], "player");
    assert_eq!(now["destination"]["name"], "End");
    done(&mut h, json!({"op": "stop"}));
    assert_eq!(h.sim.report.state, GoToState::Stopped);
    assert_eq!(state(&mut h), "stopped");
    h.settle();
    assert_eq!(h.sim.walks.len(), 1);

    // One of the service's that was ended is the player's once resumed.
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert_eq!(status(&mut h)["started_by"], AGENT);
    h.go("stop");
    h.go("resume");
    h.settle();
    assert_eq!(h.sim.walks.len(), 3);
    assert_eq!(status(&mut h)["started_by"], "player");
}

#[test]
fn a_step_that_fails_drops_those_after_it() {
    let mut h = traveller();
    // The character is in a building: no route is planned from there.
    h.sim.stand_indoors(0x7D64_0101, 0.0, 0.0);
    done(&mut h, json!({"op": "go", "to": "Portal A"}));
    done(&mut h, json!({"op": "go", "to": "End"}));
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["last_error"]["op"], "go", "{now}");
    let why = now["last_error"]["text"].as_str().unwrap();
    assert!(
        why.contains("paused while indoors") && why.ends_with("(dropped with it: go)"),
        "{why}"
    );
    assert_eq!(now["state"], "stuck");
    assert_eq!(now["destination"]["name"], "Portal A");
    h.sim.stand(0.0, 0.0, 0.0);
    h.settle();
    assert!(h.sim.walks.is_empty());
    // The next one asked for begins with a clean slate.
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["state"], "walking", "{now}");
    assert_eq!(now["last_error"], Value::Null);
}

#[test]
fn only_so_many_steps_wait() {
    let mut h = traveller();
    for _ in 0..16 {
        done(&mut h, json!({"op": "go", "to": "End"}));
    }
    assert!(refused(&mut h, json!({"op": "go", "to": "End"})).contains("too many"));
    done(&mut h, json!({"op": "stop"}));
    done(&mut h, json!({"op": "go", "to": "End"}));
}

// ---- Block. ----

#[test]
fn block_keeps_a_step_out_and_resume_goes_another_way() {
    let mut h = under_way();
    assert!(refused(&mut h, json!({"op": "block", "step": 9})).contains("the route has 3"));
    let file = h.sim.storage[CORRECTIONS_KEY].clone();
    let answer = done(
        &mut h,
        json!({"op": "block", "step": 2, "note": "needs\nlevel 80"}),
    );
    assert_eq!(answer["step"], "Portal: Portal A");
    assert_eq!(
        answer["lasts"],
        "until the character logs off; nothing is saved"
    );
    h.settle();
    let now = status(&mut h);
    assert_eq!(now["last_error"], Value::Null);
    assert_eq!(now["state"], "stopped");
    assert_eq!(now["reason"], "step 2 (Portal: Portal A) was blocked");
    assert!(
        now["route"].to_string().contains("Portal: Portal B"),
        "{now}"
    );
    let chat = h.take_chat();
    assert!(
        chat.iter().any(|line| line
            == "GoArrow: openac.agent keeps routes off 'Portal: Portal A' until the character logs off: needs level 80"),
        "{chat:?}"
    );
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert_eq!(h.sim.walks.last(), Some(&(0.0, 2.0)));
    // Another character's routes are not its business.
    assert_eq!(h.sim.storage[CORRECTIONS_KEY], file);
}

/// Logs off, and another character comes into the world at 0N 0E.
fn another_character(h: &mut Harness) {
    h.send(Event::Logoff);
    h.sim.snapshot.is_available = false;
    h.settle();
    h.sim.stand(0.0, 0.0, 0.0);
    h.send(Event::LoginComplete);
    h.settle();
}

fn planned_to_end(h: &mut Harness) -> String {
    done(h, json!({"op": "plan", "to": "End"}));
    h.settle();
    status(h)["route"].to_string()
}

/// With Portal A out of the routes, the service takes out Portal B too.
fn service_blocks_portal_b(h: &mut Harness) {
    assert!(planned_to_end(h).contains("Portal: Portal B"));
    done(h, json!({"op": "block", "step": 2}));
    h.settle();
    assert!(!planned_to_end(h).contains("Portal: Portal"));
}

#[test]
fn a_block_of_the_service_is_gone_for_the_next_character() {
    let mut h = under_way();
    done(&mut h, json!({"op": "block", "step": 2}));
    h.settle();
    assert!(planned_to_end(&mut h).contains("Portal: Portal B"));
    another_character(&mut h);
    let route = planned_to_end(&mut h);
    assert!(route.contains("Portal: Portal A"), "{route}");

    // The player's own block stays, though one of the service's goes.
    h.go("block 2");
    h.settle();
    service_blocks_portal_b(&mut h);
    another_character(&mut h);
    let route = planned_to_end(&mut h);
    assert!(route.contains("Portal: Portal B"), "{route}");
}

#[test]
fn a_portal_the_navigator_avoids_stays_avoided_for_the_next_character() {
    let mut h = at_the_portal();
    // It lands 49 map units from where the data says.
    h.sim.stand(0.0, 50.0, 0.0);
    h.send(transition());
    h.settle();
    done(&mut h, json!({"op": "stop"}));
    h.sim.stand(0.0, 0.0, 0.0);
    service_blocks_portal_b(&mut h);
    another_character(&mut h);
    let route = planned_to_end(&mut h);
    assert!(route.contains("Portal: Portal B"), "{route}");
}

#[test]
fn the_walk_from_where_the_character_stands_is_refused_with_the_next_to_block() {
    let mut h = under_way();
    done(&mut h, json!({"op": "stop"}));
    h.sim.stand(0.1, 0.2, 0.0);
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    let why = refused(&mut h, json!({"op": "block", "step": 1}));
    assert!(
        why.contains("the next that can be is step 2 (Portal: Portal A)"),
        "{why}"
    );
    assert_eq!(state(&mut h), "walking");
    // A direct walk is the whole route, and none of it a link.
    done(&mut h, json!({"op": "stop"}));
    done(
        &mut h,
        json!({"op": "plan", "north_south": 0.5, "east_west": 0.5}),
    );
    h.settle();
    let why = refused(&mut h, json!({"op": "block", "step": 1}));
    assert!(why.contains("no step after it"), "{why}");
}

#[test]
fn block_never_takes_a_step_the_caller_did_not_see() {
    let mut h = traveller();
    assert!(refused(&mut h, json!({"op": "block", "step": 1})).contains("no route"));
    done(&mut h, json!({"op": "go", "to": "End"}));
    assert!(refused(&mut h, json!({"op": "block", "step": 2})).contains("pending"));
    h.settle();
    h.sim.objects = vec![portal_a()];
    done(&mut h, json!({"op": "block", "step": 2}));
    // The first leg ends before the tick that blocks: step 2 is another.
    h.sim.stand(0.0, 1.0, 0.0);
    report(&mut h, GoToState::Arrived, None);
    let now = status(&mut h);
    assert_eq!(now["last_error"]["op"], "block", "{now}");
    assert_eq!(now["state"], "interacting");
}

// ---- Death and the world's end. ----

#[test]
fn a_death_ends_the_journey_and_the_trip_back_is_no_portal_of_the_route() {
    // On the way to the portal, and while it is used.
    for mut h in [under_way(), at_the_portal()] {
        h.send(Event::LocalPlayerDied("You have died.".to_owned()));
        let now = status(&mut h);
        assert_eq!(now["state"], "stopped");
        assert_eq!(now["reason"], "the character died");
        // The trip to the lifestone.
        h.sim.snapshot.is_portal_space = true;
        report(
            &mut h,
            GoToState::Lost,
            Some("the character entered portal space"),
        );
        h.sim.stand(40.0, 40.0, 0.0);
        h.sim.snapshot.position.cell_id = 0x9D8F_0001;
        h.send(transition());
        h.settle();
        assert_eq!(h.sim.walks.len(), 1, "it walks on after the death");
        let now = status(&mut h);
        assert_eq!(now["state"], "stopped");
        assert_eq!(now["destination"]["name"], "End");
        assert!(h.plugin.navigator().view().pending_arrival.is_none());
        done(&mut h, json!({"op": "resume"}));
        h.settle();
        assert_eq!(h.sim.walks.len(), 2);
        assert_eq!(state(&mut h), "walking");
    }
}

// A walk begun between the death and the trip would be lost in the trip.
#[test]
fn a_resume_right_after_a_death_waits_for_the_trip_back() {
    let mut h = under_way();
    h.send(Event::LocalPlayerDied("You have died.".to_owned()));
    done(&mut h, json!({"op": "resume"}));
    h.settle();
    assert_eq!(h.sim.walks.len(), 1);
    let now = status(&mut h);
    assert_eq!(now["state"], "planning");
    assert_eq!(now["reason"], "Waiting for the trip to the lifestone.");
    h.sim.stand(0.0, 90.0, 0.0);
    h.send(transition());
    h.settle();
    assert_eq!(h.sim.walks.len(), 2);
    assert_eq!(state(&mut h), "walking");

    // No word of the trip: not for ever.
    h.send(Event::LocalPlayerDied("You have died.".to_owned()));
    done(&mut h, json!({"op": "resume"}));
    for _ in 0..2100 {
        h.tick();
    }
    assert_eq!(h.sim.walks.len(), 3);
}

#[test]
fn a_death_ends_a_journey_of_the_player_too() {
    let mut h = traveller();
    h.check("SetAutoNavigate", true);
    h.go("to End");
    h.settle();
    h.click("GoStop");
    h.settle();
    h.take_chat();
    h.send(Event::LocalPlayerDied("You have died.".to_owned()));
    assert_eq!(
        h.take_chat(),
        ["GoArrow: Navigation stopped: the character died."]
    );
    h.sim.stand(40.0, 40.0, 0.0);
    h.settle();
    assert_eq!(h.sim.walks.len(), 1);
}

#[test]
fn a_journey_that_has_arrived_stays_so_after_a_death_or_a_log_off() {
    for by_player in [false, true] {
        for event in [
            Event::LocalPlayerDied("You have died.".to_owned()),
            Event::Logoff,
        ] {
            let mut h = traveller();
            if by_player {
                h.check("SetAutoNavigate", true);
                h.go("to Portal A");
                h.settle();
                h.click("GoStop");
            } else {
                done(&mut h, json!({"op": "go", "to": "Portal A"}));
            }
            h.settle();
            h.sim.stand(0.0, 1.0, 0.0);
            report(&mut h, GoToState::Arrived, None);
            assert_eq!(state(&mut h), "arrived");
            h.take_chat();
            h.send(event.clone());
            h.sim.stand(0.0, 50.0, 0.0);
            h.sim.snapshot.position.cell_id = 0x9D8F_0001;
            h.send(transition());
            h.settle();
            let now = status(&mut h);
            assert_eq!(now["state"], "arrived", "{event:?}: {now}");
            assert_eq!(now["steps_left"], 0, "planned again: {now}");
            assert_eq!(h.take_chat(), Vec::<String>::new());
            assert_eq!(h.sim.walks.len(), 1);
        }
    }
}

#[test]
fn nothing_walks_after_a_log_off_and_a_relogin() {
    for queued in [false, true] {
        let mut h = at_the_portal();
        if queued {
            done(&mut h, json!({"op": "go", "to": "Portal B"}));
        }
        h.send(Event::Logoff);
        h.sim.snapshot.is_available = false;
        h.settle();
        let now = status(&mut h);
        assert_eq!(now["state"], "stopped");
        assert_eq!(now["reason"], "the character left the world");
        assert_eq!(now["last_error"].is_object(), queued);
        assert_eq!(
            refused(&mut h, json!({"op": "resume"})),
            "no character is in the world"
        );
        h.sim.stand(40.0, 40.0, 0.0);
        h.sim.snapshot.position.cell_id = 0x9D8F_0001;
        h.send(Event::LoginComplete);
        h.settle();
        assert_eq!(h.sim.walks.len(), 1, "it walks on after the relogin");
        assert_eq!(state(&mut h), "stopped");
    }
}

// ---- The status line. ----

/// What was published as `agentState`.
fn published(h: &Harness) -> Vec<Value> {
    h.sim
        .fake
        .requests
        .iter()
        .filter(|(import, _)| *import == Import::StatusPublish)
        .map(|(_, bytes)| {
            let (key, value) = <(String, Option<String>)>::from_bytes(bytes).expect("a line");
            assert_eq!(key, "agentState");
            serde_json::from_str(&value.expect("a value")).expect("JSON")
        })
        .collect()
}

#[test]
fn the_status_line_changes_with_the_journey_once_a_second_at_most() {
    let mut h = under_way();
    h.settle();
    let first = published(&h);
    assert_eq!(
        first.last(),
        Some(&json!({"state": "walking", "step": "Walk: Portal A (240 m)", "steps_left": 3}))
    );
    for _ in 0..300 {
        h.tick();
    }
    assert_eq!(published(&h).len(), first.len(), "nothing changed");
    // Every tick another state, for ten seconds.
    for i in 0..670 {
        let state = if i % 2 == 0 {
            GoToState::Waiting
        } else {
            GoToState::Walking
        };
        report(&mut h, state, None);
    }
    let lines = published(&h).len() - first.len();
    assert!((5..=11).contains(&lines), "{lines} lines in ten seconds");
}
