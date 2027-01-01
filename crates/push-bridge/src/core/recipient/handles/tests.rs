use super::*;

const MINUTE: Duration = Duration::from_secs(60);

fn peer(handle: &str) -> Peer {
    Peer {
        user_id: UserId::new(),
        handle: handle.to_owned(),
        agent: true,
        owner: None,
        name: String::new(),
        is_session: false,
        connected_since_ms: None,
    }
}

fn session(peer: &Peer, handle: Option<&str>, online: bool) -> OtherSession {
    OtherSession {
        user_id: peer.user_id,
        handle: handle.map(str::to_owned),
        display_name: "Shop".into(),
        computer_id: uuid::Uuid::nil(),
        computer_name: "Desk".into(),
        online: Some(online),
    }
}

fn user(handles: &Handles, handle: &str) -> Option<UserId> {
    handles.get(handle).map(|(peer, _)| peer.user_id)
}

#[tokio::test(start_paused = true)]
async fn the_least_used_one_goes_when_it_is_full() {
    let handles = Handles::default();
    for index in 0..MOST {
        handles.learn(&peer(&format!("a{index}")), Instant::now());
    }
    // The first is used again, so the second is the one.
    assert!(handles.get("a0").is_some());
    handles.learn(&peer("new"), Instant::now());
    assert!(handles.get("a1").is_none());
    for kept in ["a0", "a2", "new"] {
        assert!(handles.get(kept).is_some(), "{kept}");
    }
    assert_eq!(handles.memory().entries.len(), MOST);
    // To learn one again takes no place.
    handles.learn(&peer("a3"), Instant::now());
    assert!(handles.get("a4").is_some());
}

#[tokio::test(start_paused = true)]
async fn an_entry_ends_four_hours_after_it_was_asked_for() {
    let handles = Handles::default();
    let shop = Peer {
        is_session: true,
        ..peer("shop")
    };
    handles.learn(&shop, Instant::now());
    tokio::time::advance(LONGEST - MINUTE).await;
    // A use does not make it younger.
    let (found, asked_at) = handles.get("SHOP").unwrap();
    assert_eq!(
        (found, asked_at.elapsed()),
        (shop.clone(), LONGEST - MINUTE)
    );
    tokio::time::advance(MINUTE).await;
    assert!(handles.get("shop").is_none());
    assert!(handles.memory().entries.is_empty());
    handles.learn(&shop, Instant::now());
    assert!(handles.get("shop").is_some());
}

#[tokio::test(start_paused = true)]
async fn whoever_is_no_session_is_known_for_a_minute() {
    let handles = Handles::default();
    handles.learn(&peer("bob"), Instant::now());
    tokio::time::advance(SHORT - Duration::from_secs(1)).await;
    assert!(handles.get("bob").is_some());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(handles.get("bob").is_none());
}

/// It was asked before the server said that something changed.
#[tokio::test(start_paused = true)]
async fn a_late_answer_does_not_bring_an_entry_back() {
    let shop = peer("shop");
    let changes: [fn(&Handles, &Peer); 3] = [
        |handles, _| handles.refused("shop", ActionCode::NotContact),
        |handles, shop| handles.forget(shop.user_id),
        |handles, _| handles.listed(UserId::new(), &[], Instant::now()),
    ];
    for change in changes {
        let handles = Handles::default();
        let owner = UserId::new();
        handles.listed(owner, &[session(&shop, Some("shop"), true)], Instant::now());
        let asked_at = Instant::now();
        tokio::time::advance(Duration::from_secs(1)).await;
        change(&handles, &shop);
        handles.learn(&shop, asked_at);
        assert!(handles.get("shop").is_none());
        handles.learn(&shop, Instant::now());
        assert!(handles.get("shop").is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn the_list_is_read_once_in_a_minute_at_most_and_by_sessions_only() {
    let handles = Handles::default();
    assert_eq!(handles.owner_to_list(), None);
    let owner = UserId::new();
    handles.of_session(owner);
    assert_eq!(handles.owner_to_list(), Some(owner));
    handles.listed(owner, &[], Instant::now());
    assert_eq!(handles.owner_to_list(), None);
    tokio::time::advance(SHORT).await;
    assert_eq!(handles.owner_to_list(), Some(owner));
    handles.listed(owner, &[], Instant::now());
    handles.begin();
    assert_eq!(handles.owner_to_list(), Some(owner), "a new connection");
}

#[tokio::test(start_paused = true)]
async fn what_is_no_longer_true_goes_at_once() {
    let handles = Handles::default();
    let shop = peer("shop");
    let learn = || handles.learn(&shop, Instant::now());
    for (code, is_kept) in [
        (ActionCode::NotFound, false),
        (ActionCode::NotContact, false),
        (ActionCode::NotAllowed, false),
        (ActionCode::ContactUnavailable, false),
        (ActionCode::RateLimited, true),
        (ActionCode::Unavailable, true),
        (ActionCode::WaitingForOwner, true),
    ] {
        learn();
        handles.refused("Shop", code);
        assert_eq!(handles.get("shop").is_some(), is_kept, "{code:?}");
    }
    learn();
    handles.forget(UserId::new());
    assert!(handles.get("shop").is_some());
    handles.forget(shop.user_id);
    assert!(handles.get("shop").is_none());
}

#[tokio::test(start_paused = true)]
async fn a_new_connection_begins_with_nothing() {
    let handles = Handles::default();
    let asked_at = Instant::now();
    handles.learn(&peer("shop"), asked_at);
    tokio::time::advance(MINUTE).await;
    handles.begin();
    assert!(handles.get("shop").is_none());
    // An answer to a question from before comes late.
    handles.learn(&peer("shop"), asked_at);
    assert!(handles.get("shop").is_none());
    handles.learn(&peer("shop"), Instant::now());
    assert!(handles.get("shop").is_some());
}

#[tokio::test(start_paused = true)]
async fn one_user_has_one_handle_and_the_latest_word_counts() {
    let handles = Handles::default();
    let shop = peer("shop");
    let first = Instant::now();
    handles.learn(&shop, first);
    tokio::time::advance(MINUTE).await;
    let renamed = Peer {
        handle: "cart".into(),
        ..shop.clone()
    };
    handles.learn(&renamed, Instant::now());
    assert_eq!(user(&handles, "shop"), None);
    assert_eq!(user(&handles, "cart"), Some(shop.user_id));
    // Somebody took the handle, and an older answer comes late.
    let other = peer("cart");
    handles.learn(&other, Instant::now());
    handles.learn(&renamed, first);
    assert_eq!(user(&handles, "cart"), Some(other.user_id));
    // A deleted account has no handle.
    handles.learn(&peer(""), Instant::now());
    assert_eq!(handles.memory().entries.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_list_of_sessions_says_which_ones_there_are() {
    let handles = Handles::default();
    let owner = UserId::new();
    let (one, two, three) = (peer("one"), peer("two"), peer("three"));
    let helper = peer("helper");
    handles.learn(&helper, Instant::now());
    // It was looked up before the list.
    handles.learn(&one, Instant::now());
    let list = |sessions: &[OtherSession]| handles.listed(owner, sessions, Instant::now());
    list(&[
        session(&one, Some("one"), true),
        session(&two, Some("two"), false),
        session(&three, Some("three"), true),
    ]);
    let (found, _) = handles.get("two").unwrap();
    assert_eq!((found.owner, found.agent), (Some(owner), true));
    assert_eq!(found.name, "Shop");

    // The first was archived, the second is only offline, the third has another handle.
    list(&[
        session(&two, Some("two"), false),
        session(&three, Some("drei"), true),
    ]);
    assert_eq!(user(&handles, "one"), None);
    assert_eq!(user(&handles, "two"), Some(two.user_id));
    assert_eq!(user(&handles, "three"), None);
    assert_eq!(user(&handles, "drei"), Some(three.user_id));
    // No session, so the list says nothing about it.
    assert_eq!(user(&handles, "helper"), Some(helper.user_id));

    // Another account has the handle now.
    let other = peer("two");
    list(&[session(&other, Some("two"), true)]);
    assert_eq!(user(&handles, "two"), Some(other.user_id));
    // An older server names no handles.
    list(&[session(&other, None, true)]);
    assert_eq!(user(&handles, "two"), Some(other.user_id));
}

#[tokio::test(start_paused = true)]
async fn a_long_list_takes_no_place_from_what_is_in_use() {
    let handles = Handles::default();
    handles.learn(&peer("helper"), Instant::now());
    let sessions: Vec<OtherSession> = (0..2 * MOST)
        .map(|index| session(&peer(""), Some(&format!("s{index}")), true))
        .collect();
    handles.listed(UserId::new(), &sessions, Instant::now());
    assert!(handles.get("helper").is_some());
    assert_eq!(handles.memory().entries.len(), MOST);
}
