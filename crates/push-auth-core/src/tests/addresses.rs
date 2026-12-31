//! The limits for an email address count every spelling that the database takes for it as one.

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::agents::call_from;
use super::{Offer, World, world};
use crate::service::Signup;

/// Two spellings of one address for the database.
const SPELLINGS: [(&str, &str); 2] = [
    ("iris@example.com", "\u{130}ris@example.com"),
    ("\u{3b1}\u{3c3}@example.com", "\u{391}\u{3a3}@example.com"),
];

/// Each route that counts by address, and how many requests for one it takes.
const ROUTES: [(&str, usize); 4] = [
    ("/v1/auth/signup", 5),
    ("/v1/auth/login", 10),
    ("/v1/auth/verify/resend", 3),
    ("/v1/auth/password/forgot", 3),
];

async fn verified(world: &World, email: &str, handle: &str) {
    let signup = Signup {
        email: email.to_owned(),
        password: "correct horse".to_owned(),
        handle: handle.to_owned(),
        display_name: "Iris".to_owned(),
    };
    world.auth.signup(signup).await.unwrap();
    sqlx::query("UPDATE auth.user_account SET email_verified_at = now() WHERE handle = $1")
        .bind(handle)
        .execute(&world.pool)
        .await
        .unwrap();
}

async fn ask(router: &Router, path: &str, email: &str, number: usize) -> (StatusCode, Value) {
    let mut body = json!({"email": email});
    if path == "/v1/auth/login" {
        body["password"] = json!("wrong horse");
    }
    if path == "/v1/auth/signup" {
        body["password"] = json!("correct horse");
        body["handle"] = json!(format!("visitor{number}"));
        body["display_name"] = json!("Iris");
    }
    call_from(router, "POST", path, "", body, Some("198.51.100.7")).await
}

/// The answers to requests that change the spelling each time, up to the first one too many.
async fn answers(world: &World, spellings: (&str, &str)) -> Vec<(StatusCode, Value)> {
    let mut answers = Vec::new();
    for (path, limit) in ROUTES {
        for number in 0..=limit {
            let email = if number % 2 == 0 {
                spellings.0
            } else {
                spellings.1
            };
            let (status, mut body) = ask(&world.router, path, email, number).await;
            let is_limited = status == StatusCode::TOO_MANY_REQUESTS;
            assert_eq!(is_limited, number == limit, "{path} {number}: {body}");
            body["error"]["retry_after_s"].take();
            answers.push((status, body));
        }
    }
    answers
}

#[tokio::test]
async fn every_spelling_of_an_address_has_one_count_with_and_without_an_account() {
    for spellings in SPELLINGS {
        let (with, without) = (world(Offer::Password).await, world(Offer::Password).await);
        verified(&with, spellings.0, "iris").await;
        for spelling in [spellings.0, spellings.1] {
            with.auth.login(spelling, "correct horse").await.unwrap();
        }
        let known = answers(&with, spellings).await;
        assert_eq!(known, answers(&without, spellings).await);
    }
}

#[tokio::test]
async fn an_address_with_other_letters_signs_in_and_has_a_count_of_its_own() {
    let world = world(Offer::Password).await;
    verified(&world, "J\u{f6}rg@b\u{fc}cher.example", "joerg").await;
    let path = "/v1/auth/login";
    for number in 0..11 {
        ask(&world.router, path, "jorg@bucher.example", number).await;
    }
    let body = json!({"email": " j\u{d6}RG@B\u{dc}CHER.example", "password": "correct horse"});
    let ip = Some("198.51.100.7");
    let (status, answer) = call_from(&world.router, "POST", path, "", body, ip).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn a_text_that_is_no_address_is_refused_as_before() {
    let world = world(Offer::Password).await;
    for email in ["", "iris", "iris\u{0}@example.com"] {
        for (path, _) in ROUTES {
            let (status, answer) = ask(&world.router, path, email, 0).await;
            let expected = if path == "/v1/auth/login" {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::BAD_REQUEST
            };
            assert_eq!(status, expected, "{path}: {answer}");
        }
    }
}
