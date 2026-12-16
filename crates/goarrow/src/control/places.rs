//! Places for the control service: found by name, named by an id that fits
//! one place only, and written as JSON.

use std::rc::Rc;

use openac_plugin::chat_coordinates;
use serde_json::{Value, json};

use crate::coords::Coordinates;
use crate::database::LocationDatabase;
use crate::location::Location;
use crate::text;
use crate::window::kind_text;

/// What a name comes to.
#[derive(Debug)]
pub(super) enum Found {
    /// One place.
    Place(Rc<Location>),
    /// Coordinates: north-south, east-west.
    Point(f64, f64),
    /// More than one place.
    Several(Vec<Rc<Location>>),
    /// None.
    Nothing,
}

/// A place there is a way to: not retired, and standing somewhere.
fn is_usable(place: &Location) -> bool {
    !place.is_retired && (place.has_coordinates() || place.indoor_position.is_some())
}

/// The places whose name contains `name`, ignoring case: those called
/// exactly that first, then those that begin with it, then by name. One
/// listed twice in the data is given once.
pub(super) fn named_like(database: &LocationDatabase, name: &str) -> Vec<Rc<Location>> {
    let mut found: Vec<(u8, String, Rc<Location>)> = database
        .search_locations(name)
        .into_iter()
        .filter(|place| is_usable(place))
        .map(|place| {
            let rank = if text::eq_ignore_case(&place.name, name) {
                0
            } else if text::starts_with_ignore_case(&place.name, name) {
                1
            } else {
                2
            };
            (rank, text::fold(&place.name), place)
        })
        .collect();
    found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut seen = std::collections::HashSet::new();
    found
        .into_iter()
        .map(|(_, _, place)| place)
        .filter(|place| seen.insert((place.id, fingerprint(place))))
        .collect()
}

/// What `name` means: the place with that id, else the one called exactly
/// that, else the one whose name contains it, else coordinates.
pub(super) fn the_one(database: &LocationDatabase, name: &str) -> Found {
    if let Some(place) = by_id(database, name) {
        return Found::Place(place);
    }
    let like = named_like(database, name);
    let exact: Vec<Rc<Location>> = like
        .iter()
        .filter(|place| text::eq_ignore_case(&place.name, name))
        .cloned()
        .collect();
    if like.is_empty()
        && let Some(point) = chat_coordinates::try_parse(name)
    {
        return Found::Point(point.north_south, point.east_west);
    }
    let mut fitting = if exact.is_empty() { like } else { exact };
    match fitting.len() {
        0 => Found::Nothing,
        1 => Found::Place(fitting.remove(0)),
        _ => Found::Several(fitting),
    }
}

/// A number made of what a place is, the same each time the data is read
/// (FNV-1a).
fn fingerprint(place: &Location) -> u64 {
    let exit = place.exit_coords();
    let numbers = [
        u64::from(place.kind.0),
        place.coords.ns.to_bits(),
        place.coords.ew.to_bits(),
        // The portal table and corrections move an arrival, so whether
        // there is one, not where.
        u64::from(!exit.is_none()),
        u64::from(place.indoor_position.map_or(0, |p| p.cell_id)),
    ];
    place
        .name
        .bytes()
        .chain(numbers.iter().flat_map(|number| number.to_le_bytes()))
        .fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
        })
}

/// An id that fits this place only: the data's own number where no other
/// place has it, else one made of what the place is.
fn id_of(database: &LocationDatabase, place: &Location) -> String {
    let own = place.id > 0
        && database
            .all_locations()
            .iter()
            .filter(|other| other.id == place.id)
            .count()
            == 1;
    if own {
        format!("#{}", place.id)
    } else {
        format!("#x{:016x}", fingerprint(place))
    }
}

fn by_id(database: &LocationDatabase, id: &str) -> Option<Rc<Location>> {
    let id = id.strip_prefix('#')?;
    let mut places = database.all_locations().iter().filter(|p| is_usable(p));
    if let Some(made) = id.strip_prefix('x') {
        let made = u64::from_str_radix(made, 16).ok()?;
        return places.find(|place| fingerprint(place) == made).cloned();
    }
    let number: i32 = id.parse().ok().filter(|number| *number > 0)?;
    let place = places.find(|place| place.id == number)?;
    (id_of(database, place) == format!("#{number}")).then(|| place.clone())
}

/// A map coordinate for JSON: to a thousandth of a map unit (24 cm).
fn map_units(value: f64) -> Value {
    if value.is_finite() {
        json!((value * 1000.0).round() / 1000.0)
    } else {
        Value::Null
    }
}

/// A place's JSON.
pub(super) fn json(database: &LocationDatabase, place: &Location) -> Value {
    json!({
        "id": id_of(database, place),
        "name": place.name,
        "kind": kind_text(place.kind),
        "coordinates": place.coords.to_string(),
        "north_south": map_units(place.coords.ns),
        "east_west": map_units(place.coords.ew),
    })
}

/// A map point's JSON: a place without an id.
pub(super) fn point(ns: f64, ew: f64) -> Value {
    unlisted(&Coordinates::new(ns, ew).to_string(), "Coordinates", ns, ew)
}

/// The JSON of what is in no list of places: it has no id.
pub(super) fn unlisted(name: &str, kind: &str, ns: f64, ew: f64) -> Value {
    let at = Coordinates::new(ns, ew);
    json!({
        "id": null,
        "name": name,
        "kind": kind,
        "coordinates": at.to_string(),
        "north_south": map_units(ns),
        "east_west": map_units(ew),
    })
}
