use super::super::testing::vapid;
use super::*;

const APPLE: &str = "https://web.push.apple.com";
const GOOGLE: &str = "https://fcm.googleapis.com";

impl Tokens {
    /// For the tests of the client.
    pub(crate) fn is_proven(&self, audience: &str) -> bool {
        let by_audience = self.lock();
        let token = by_audience.get(audience).expect("a token was signed");
        token.is_proven
    }
}

fn start() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}

/// Asks for tokens of `count` hosts that a user made up.
fn flood(tokens: &Tokens, count: usize, now: DateTime<Utc>) {
    for number in 0..count {
        let audience = format!("https://invented-{number}.push.apple.com");
        tokens.authorization(&audience, now).unwrap();
    }
}

fn kept(tokens: &Tokens) -> usize {
    tokens.by_audience.lock().unwrap().len()
}

#[test]
fn uses_one_token_for_hours() {
    let tokens = Tokens::new(vapid());

    let first = tokens.authorization(APPLE, start()).unwrap();

    for minutes in [0, 1, 60, 359] {
        let now = start() + TimeDelta::minutes(minutes);
        let again = tokens.authorization(APPLE, now).unwrap();
        assert!(again == first, "after {minutes} minutes");
    }
}

#[test]
fn makes_a_new_token_long_before_the_old_one_ends() {
    let tokens = Tokens::new(vapid());
    let first = tokens.authorization(APPLE, start()).unwrap();
    let later = start() + USE_FOR;

    let second = tokens.authorization(APPLE, later).unwrap();

    assert!(second != first);
    assert!(tokens.authorization(APPLE, later).unwrap() == second);
    assert_eq!(kept(&tokens), 1);
}

/// A token from the future would be refused when its end is more than 24 hours away.
#[test]
fn makes_a_new_token_when_the_clock_was_set_back() {
    let tokens = Tokens::new(vapid());
    let first = tokens.authorization(APPLE, start()).unwrap();

    let second = tokens
        .authorization(APPLE, start() - TimeDelta::hours(13))
        .unwrap();

    assert!(second != first);
}

/// Two sends can read the clock in one order and ask for the token in the other.
#[test]
fn keeps_the_token_when_a_send_read_the_clock_a_little_earlier() {
    let tokens = Tokens::new(vapid());
    let first = tokens.authorization(APPLE, start()).unwrap();

    let second = tokens
        .authorization(APPLE, start() - TimeDelta::milliseconds(20))
        .unwrap();

    assert!(second == first);
}

#[test]
fn each_host_has_its_own_token() {
    let tokens = Tokens::new(vapid());

    let apple = tokens.authorization(APPLE, start()).unwrap();
    let google = tokens.authorization(GOOGLE, start()).unwrap();

    assert!(apple != google);
    assert!(tokens.authorization(APPLE, start()).unwrap() == apple);
}

#[test]
fn sends_at_the_same_time_share_one_token() {
    let tokens = Tokens::new(vapid());
    let barrier = std::sync::Barrier::new(8);
    let ask = || {
        barrier.wait();
        tokens.authorization(APPLE, start()).unwrap()
    };

    let answers: Vec<HeaderValue> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8).map(|_| scope.spawn(ask)).collect();
        let answers = threads.into_iter().map(|thread| thread.join().unwrap());
        answers.collect()
    });

    assert!(answers.iter().all(|answer| *answer == answers[0]));
}

#[test]
fn keeps_a_limited_number_of_tokens() {
    let tokens = Tokens::new(vapid());

    flood(&tokens, MAX_TOKENS + 20, start());

    assert_eq!(kept(&tokens), MAX_TOKENS);
}

#[test]
fn invented_hosts_do_not_push_out_a_real_one() {
    let tokens = Tokens::new(vapid());
    let first = tokens.authorization(APPLE, start()).unwrap();
    tokens.confirm(APPLE);

    flood(&tokens, 3 * MAX_TOKENS, start() + TimeDelta::minutes(1));

    let later = start() + TimeDelta::minutes(2);
    assert!(tokens.authorization(APPLE, later).unwrap() == first);
}

#[test]
fn a_real_host_stays_real_with_its_next_token() {
    let tokens = Tokens::new(vapid());
    tokens.authorization(APPLE, start()).unwrap();
    tokens.confirm(APPLE);
    let later = start() + USE_FOR;
    let second = tokens.authorization(APPLE, later).unwrap();

    flood(&tokens, 3 * MAX_TOKENS, later + TimeDelta::minutes(1));

    let after = later + TimeDelta::minutes(2);
    assert!(tokens.authorization(APPLE, after).unwrap() == second);
}

#[test]
fn real_hosts_alone_keep_the_limit_and_the_newest_stay() {
    let tokens = Tokens::new(vapid());
    let audience = |number: usize| format!("https://wns2-{number}.notify.windows.com");
    let at = |number: usize| start() + TimeDelta::seconds(number as i64);
    let mut signed = Vec::new();
    for number in 0..=MAX_TOKENS {
        signed.push(tokens.authorization(&audience(number), at(number)).unwrap());
        tokens.confirm(&audience(number));
    }

    assert_eq!(kept(&tokens), MAX_TOKENS);
    let now = at(MAX_TOKENS + 1);
    assert!(tokens.authorization(&audience(1), now).unwrap() == signed[1]);
    assert!(tokens.authorization(&audience(0), now).unwrap() != signed[0]);
}

#[test]
fn confirming_an_unknown_host_keeps_nothing() {
    let tokens = Tokens::new(vapid());

    tokens.confirm(APPLE);

    assert_eq!(kept(&tokens), 0);
}

#[test]
fn a_header_dump_does_not_show_the_token() {
    let authorization = Tokens::new(vapid()).authorization(APPLE, start()).unwrap();

    assert!(authorization.is_sensitive());
    assert_eq!(format!("{authorization:?}"), "Sensitive");
}
