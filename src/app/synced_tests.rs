use super::*;
use crate::commands::sync::Failed;
use crate::data::store::Store;
use crate::data::sync::Machine;

const ME: &str = "31779d79-0e0b-42d1-afd4-67eab976c811";
const WS: WorkspaceId = WorkspaceId(7);
const NOW: i64 = 10_000_000;

fn hosted(slug: &str, active: Option<(&str, &str)>) -> Hosted {
    Hosted {
        uuid: format!("uuid-{slug}"),
        origin: "example.invalid/o/r".into(),
        slug: slug.into(),
        epoch: 1,
        active: active.map(|(id, name)| Machine {
            id: id.into(),
            name: name.into(),
        }),
        returned: false,
        token: None,
        work: None,
        head: None,
        synced_at: Some(NOW - 240_000),
        request: None,
        archived_at: None,
        seen: None,
    }
}

fn listed(hosted: Hosted) -> Listed {
    Listed {
        host: Some("mini".into()),
        repo: Some("r".into()),
        active_here: false,
        hosted,
    }
}

fn listing(workspaces: Vec<Listed>) -> Listing {
    Listing {
        workspaces,
        failed: Vec::new(),
        answered: vec!["mini".into()],
    }
}

/// A copy of `feat`, which `mini` hosts.
fn synced(active: bool, row: Hosted) -> Synced {
    let mut link = WorkspaceSync::active(WS, "uuid-feat".into(), Some("mini".into()), 1);
    link.active = active;
    let mut s = Synced::default();
    s.links.insert(WS, link);
    s.update(listing(vec![listed(row)]));
    s
}

fn text(s: &Synced, error: bool) -> String {
    s.badge(WS, error, ME, NOW).unwrap().text()
}

#[test]
fn an_active_workspace_is_synced_or_says_how_far_behind_it_is() {
    let mut s = synced(true, hosted("feat", Some((ME, "me"))));
    assert_eq!(text(&s, false), "sync pending 4m", "by the host's record");
    s.checked.insert(WS, NOW - 31_000);
    assert_eq!(text(&s, false), "synced");
    assert_eq!(text(&s, true), "sync pending 31s", "the last one failed");
    s.checked.insert(WS, NOW - 180_000);
    assert_eq!(text(&s, false), "sync pending 3m", "too long ago");
    s.links.get_mut(&WS).unwrap().leaving = true;
    assert_eq!(text(&s, false), "handing over");

    let mut unknown = Synced {
        links: s.links.clone(),
        ..Default::default()
    };
    unknown.links.get_mut(&WS).unwrap().leaving = false;
    assert_eq!(text(&unknown, false), "sync pending");
    assert_eq!(s.badge(WorkspaceId(1), false, ME, NOW), None, "not synced");
}

#[test]
fn an_inactive_copy_says_where_the_workspace_is() {
    let mut s = synced(false, hosted("feat", Some(("other", "laptop"))));
    assert_eq!(text(&s, false), "on laptop");
    s.links.get_mut(&WS).unwrap().diverged = Some("refs/x".into());
    assert_eq!(text(&s, false), "diverged");

    assert_eq!(
        text(&synced(false, hosted("feat", None)), false),
        "free to pick up"
    );

    // What was listed before this machine let go of it.
    let mut row = hosted("feat", Some((ME, "me")));
    assert_eq!(
        text(&synced(false, row.clone()), false),
        "on another machine"
    );
    row.epoch = 2;
    assert_eq!(text(&synced(false, row), false), "pickup unfinished");
}

#[test]
fn a_copy_is_stale_only_when_its_host_says_so() {
    let mut row = hosted("feat", None);
    row.archived_at = Some(1);
    let s = synced(false, row);
    assert_eq!(text(&s, false), "stale copy");
    assert_eq!(
        s.stale_reason(&s.links[&WS]).unwrap(),
        "it was archived on mini"
    );

    let mut s = synced(false, hosted("feat", Some(("other", "laptop"))));
    s.update(listing(vec![]));
    assert_eq!(text(&s, false), "stale copy", "mini has it no more");
    let never_asked = Synced {
        links: s.links.clone(),
        ..Default::default()
    };
    assert_eq!(text(&never_asked, false), "on another machine");
}

#[test]
fn a_host_that_fails_is_named_and_keeps_its_workspaces() {
    let mut s = synced(false, hosted("feat", Some(("other", "lap\u{1b}top"))));
    s.update(Listing {
        workspaces: vec![],
        failed: vec![Failed {
            host: "mini".into(),
            error: "host mini (u@mini): no route".into(),
        }],
        answered: vec![],
    });
    assert_eq!(
        text(&s, false),
        "on laptop",
        "and without control characters"
    );
    assert_eq!(
        s.failed,
        [("mini".into(), "host mini (u@mini): no route".into())]
    );
    s.update(listing(vec![]));
    assert!(s.failed.is_empty() && s.listed.is_empty());
}

#[test]
fn only_workspaces_without_a_copy_here_get_a_row_of_their_own() {
    let store = Store::open_in_memory().unwrap();
    store
        .add_repo(std::path::Path::new("/tmp/r"), "r", "")
        .unwrap();
    let mut app = App::new(store, "/tmp/wsx-test".into()).unwrap();
    app.refresh().unwrap();
    app.synced = synced(false, hosted("feat", Some(("other", "laptop"))));
    let mut unregistered = listed(hosted("nowhere", None));
    unregistered.repo = None;
    let mut archived = listed(hosted("old", None));
    archived.hosted.archived_at = Some(1);
    app.synced.update(listing(vec![
        listed(hosted("feat", Some(("other", "laptop")))),
        listed(hosted("new", Some(("other", "laptop")))),
        unregistered,
        archived,
    ]));
    let items = app.elsewhere_items(&app.repos, NOW);
    assert_eq!(items.len(), 1);
    assert_eq!(
        (items[0].slug.as_str(), items[0].ago_secs),
        ("new", Some(240))
    );
    assert_eq!(items[0].badge.text(), "on laptop");
    assert!(app.has_elsewhere(&app.repos[0]));
}

#[test]
fn what_was_sent_back_is_taken_back_unless_the_user_or_another_machine_has_a_say() {
    use crate::data::sync::{HostedSync, LastSync, PickupRequest};
    use crate::git::snapshot::Snapshot;
    let row = HostedSync {
        uuid: "u".into(),
        origin: "o".into(),
        slug: "feat".into(),
        epoch: 3,
        active: None,
        returned: true,
        last: Some(LastSync {
            snapshot: Snapshot {
                head: "h".into(),
                work: "w".into(),
            },
            bundle: "b".into(),
            synced_at: NOW - 2_000,
        }),
        request: None,
        archived_at: None,
        seen: None,
    };
    let due = |change: fn(&mut HostedSync, &mut WorkspaceSync), now| {
        let mut row = row.clone();
        let mut link = WorkspaceSync::active(WS, "u".into(), None, 1);
        link.active = false;
        change(&mut row, &mut link);
        let mut s = Synced::default();
        s.links.insert(WS, link);
        s.hosted.insert("u".into(), row);
        s.to_take_back(now).len() == 1
    };
    assert!(due(|_, _| {}, NOW));
    assert!(!due(|r, _| r.returned = false, NOW));
    assert!(!due(|r, _| r.archived_at = Some(1), NOW));
    assert!(!due(|_, l| l.active = true, NOW), "it has yet to give up");
    assert!(!due(|_, l| l.diverged = Some("ref".into()), NOW));
    let asked = |r: &mut HostedSync, _: &mut WorkspaceSync| {
        r.request = Some(PickupRequest {
            by: Machine {
                id: "c".into(),
                name: "c".into(),
            },
            wait_for_turn: false,
        });
    };
    assert!(!due(asked, NOW), "c gets to claim it first");
    assert!(due(asked, NOW + 60_000), "but it is gone");
}
