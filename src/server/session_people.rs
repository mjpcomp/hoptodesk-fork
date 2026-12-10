use super::{service::Subscriber, ConnInner};
use hbb_common::message_proto::{Message, Misc, SessionPeople, SessionPerson};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_LISTED: usize = 20;
const PENDING_LIMIT: Duration = Duration::from_secs(600);

#[derive(Default)]
struct Entry {
    key: u32,
    desktop_session: u32,
    name: String,
    verified: bool,
    org_name: String,
    kind: &'static str,
    listener: Option<ConnInner>,
    joined: bool,
    pending_since: Option<Instant>,
}

lazy_static::lazy_static! {
    static ref PEOPLE: Mutex<BTreeMap<i32, Entry>> = Default::default();
}

fn new_entry() -> Entry {
    Entry {
        key: hbb_common::rand::random::<u32>().max(1),
        ..Default::default()
    }
}

pub fn join(conn_id: i32, desktop_session: u32, name: &str, kind: &'static str, listener: Option<ConnInner>) {
    let invite_link = invite_link();
    let mut people = PEOPLE.lock().unwrap();
    drop_stale(&mut people);
    let entry = people.entry(conn_id).or_insert_with(new_entry);
    entry.desktop_session = desktop_session;
    if !entry.verified {
        entry.name = name.to_owned();
    }
    entry.kind = kind;
    entry.listener = listener;
    entry.joined = true;
    broadcast(&mut people, &invite_link);
}

pub fn set_verified(conn_id: i32, display_name: &str, org_name: &str) {
    let invite_link = invite_link();
    let mut people = PEOPLE.lock().unwrap();
    let entry = people.entry(conn_id).or_insert_with(|| Entry {
        pending_since: Some(Instant::now()),
        ..new_entry()
    });
    entry.name = display_name.to_owned();
    entry.org_name = org_name.to_owned();
    entry.verified = true;
    if entry.joined {
        broadcast(&mut people, &invite_link);
    }
}

pub fn leave(conn_id: i32) {
    let was_joined = {
        let mut people = PEOPLE.lock().unwrap();
        drop_stale(&mut people);
        people.remove(&conn_id).map_or(false, |e| e.joined)
    };
    if was_joined {
        let invite_link = invite_link();
        broadcast(&mut PEOPLE.lock().unwrap(), &invite_link);
    }
}

fn drop_stale(people: &mut BTreeMap<i32, Entry>) {
    people.retain(|_, e| e.joined || e.pending_since.map_or(true, |t| t.elapsed() < PENDING_LIMIT));
}

#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
fn invite_link() -> String {
    crate::share_link::for_this_device()
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
fn invite_link() -> String {
    String::new()
}

fn person(entry: &Entry) -> SessionPerson {
    SessionPerson {
        name: entry.name.clone(),
        verified: entry.verified,
        org_name: if entry.verified { entry.org_name.clone() } else { String::new() },
        kind: entry.kind.to_owned(),
        key: entry.key,
        ..Default::default()
    }
}

struct Present {
    id: i32,
    desktop_session: u32,
    person: SessionPerson,
}

fn others_for(present: &[Present], id: i32, desktop_session: u32) -> Vec<SessionPerson> {
    present
        .iter()
        .filter(|p| p.id != id && p.desktop_session == desktop_session)
        .take(MAX_LISTED)
        .map(|p| p.person.clone())
        .collect()
}

fn broadcast(people: &mut BTreeMap<i32, Entry>, invite_link: &str) {
    let present: Vec<Present> = people
        .iter()
        .filter(|(_, e)| e.joined)
        .map(|(id, e)| Present {
            id: *id,
            desktop_session: e.desktop_session,
            person: person(e),
        })
        .collect();
    for (id, entry) in people.iter_mut() {
        if !entry.joined {
            continue;
        }
        let others = others_for(&present, *id, entry.desktop_session);
        let Some(listener) = entry.listener.as_mut() else {
            continue;
        };
        let mut misc = Misc::new();
        misc.set_session_people(SessionPeople {
            people: others,
            invite_link: invite_link.to_owned(),
            ..Default::default()
        });
        let mut msg = Message::new();
        msg.set_misc(misc);
        listener.send(Arc::new(msg));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(id: i32, desktop_session: u32, name: &str) -> Present {
        let e = Entry {
            name: name.to_owned(),
            kind: "desktop",
            joined: true,
            ..new_entry()
        };
        Present { id, desktop_session, person: person(&e) }
    }

    #[test]
    fn unverified_people_carry_no_organization() {
        let mut e = Entry { name: "demo".to_owned(), org_name: "Example Corp".to_owned(), ..new_entry() };
        assert_eq!(person(&e).org_name, "");
        e.verified = true;
        assert_eq!(person(&e).org_name, "Example Corp");
    }

    #[test]
    fn everyone_but_the_receiving_window_is_listed() {
        let list = [present(1, 1, "demo"), present(2, 1, "demo"), present(3, 1, "user")];
        let seen: Vec<String> = others_for(&list, 1, 1).into_iter().map(|p| p.name).collect();
        assert_eq!(seen, vec!["demo".to_owned(), "user".to_owned()]);
    }

    #[test]
    fn other_windows_user_sessions_stay_apart() {
        let list = [present(1, 1, "demo"), present(2, 2, "user")];
        assert!(others_for(&list, 1, 1).is_empty());
        assert!(others_for(&list, 2, 2).is_empty());
    }

    #[test]
    fn each_person_keeps_one_key_through_a_rename() {
        let mut e = Entry { name: "DESKTOP-EXAMPLE".to_owned(), ..new_entry() };
        let before = person(&e).key;
        e.name = "Verified Name".to_owned();
        e.verified = true;
        assert_ne!(before, 0);
        assert_eq!(person(&e).key, before);
    }

    #[test]
    fn a_name_check_that_never_joins_is_dropped() {
        let mut people = BTreeMap::new();
        people.insert(1, Entry { pending_since: Instant::now().checked_sub(PENDING_LIMIT + Duration::from_secs(1)), ..Default::default() });
        people.insert(2, Entry { pending_since: Some(Instant::now()), ..Default::default() });
        people.insert(3, Entry { joined: true, ..Default::default() });
        drop_stale(&mut people);
        assert_eq!(people.keys().copied().collect::<Vec<_>>(), vec![2, 3]);
    }
}
