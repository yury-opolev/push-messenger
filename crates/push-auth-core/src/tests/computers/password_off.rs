//! While password sign-in is off, the computers of people with a password end.

use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::super::entra_user;
use super::life::Desk;
use super::names::connection;
use super::*;
use crate::computers::life::ComputerState;
use crate::service::SignIn;

const SID: &str = "0123456789abcdef";

/// A person with a password and a connected computer, where Entra ID is offered too.
async fn desk() -> Desk {
    let world = world(Offer::Both).await;
    let settings = ComputerSettings::for_audience(AUDIENCE);
    let auth = world.auth.clone().with_computers(Some(settings));
    let owner = person(&world, &auth, "owner").await;
    let key = TestKey::generate();
    let code = grant(&auth, owner, &key).await;
    let computer = connect(&auth, &key, &code).await.unwrap();
    Desk {
        world,
        auth,
        owner,
        key,
        computer,
    }
}

/// The same service without password sign-in.
fn password_off(desk: &Desk) -> Auth {
    desk.auth.clone().with_sign_in(SignIn {
        password: false,
        entra: desk.auth.entra().cloned(),
    })
}

async fn sweep(auth: &Auth) -> u64 {
    let never = CancellationToken::new();
    let sweep = auth.revoke_password_devices(&never);
    let ended = tokio::time::timeout(Duration::from_secs(10), sweep).await;
    ended.expect("the sweep ends").unwrap()
}

#[tokio::test]
async fn the_sweep_ends_the_computers_and_leaves_those_of_others() {
    let mut desk = desk().await;
    let session = desk.open(SID).await.unwrap();
    let tokens = desk.sign_in(&session).await.unwrap();
    let late = desk.open(SID).await.unwrap();
    let other = caller(&entra_user(&desk.auth, Uuid::now_v7()).await);
    let their_key = TestKey::generate();
    let code = grant(&desk.auth, other, &their_key).await;
    connect(&desk.auth, &their_key, &code).await.unwrap();
    desk.taken("computer.changed").await;

    let off = password_off(&desk);
    assert_eq!(sweep(&off).await, 1, "the device of the person");

    let ended = desk.taken("computer.changed").await;
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0]["computer_id"], json!(desk.computer));
    assert_eq!(ended[0]["ended_by"], "operator");
    let owner = desk.owner.user_id;
    let (is_connected, since) = connection(&desk, owner, session.user_id).await;
    assert_eq!((is_connected, since), (json!(false), Value::Null));
    let refused = desk.auth.refresh(&tokens.refresh_token).await;
    assert_eq!(refused, Err(AuthError::Unauthorized));
    let theirs = desk.auth.computers_of(other).await.unwrap().remove(0);
    assert_eq!(theirs.state, ComputerState::Connected);

    // With password sign-in on again, the computer has to be connected again.
    let refused = desk.open(SID).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::ComputerDisconnected));
    assert_eq!(sweep(&off).await, 0);
    assert!(desk.taken("computer.changed").await.is_empty());
    let login = desk.auth.login("owner@example.com", "correct horse").await;
    let token = login.unwrap().token;
    let device = desk
        .auth
        .register_device(&token, Uuid::now_v7(), "Phone", "ios");
    desk.owner = caller(&device.await.unwrap());
    desk.reconnect().await;
    let refused = desk.sign_in(&late).await;
    assert_eq!(refused, Err(AuthError::Unauthorized));
}

#[tokio::test]
async fn a_session_is_refused_before_the_sweep_comes_by() {
    let mut desk = desk().await;
    let first = desk.open(SID).await.unwrap();
    let tokens = desk.sign_in(&first).await.unwrap();
    let late = desk.open(SID).await.unwrap();
    let on = desk.auth.clone();
    desk.auth = password_off(&desk);
    let refused = desk.open(SID).await.map(|_| ());
    assert_eq!(refused, Err(AuthError::SignInNotPermitted));
    let refused = desk.sign_in(&late).await;
    assert_eq!(refused, Err(AuthError::Unauthorized));
    let refused = desk.auth.refresh(&tokens.refresh_token).await;
    assert_eq!(refused, Err(AuthError::SignInNotPermitted));
    desk.auth = on;
    desk.open(SID).await.unwrap();
}

#[tokio::test]
async fn several_replicas_end_each_computer_once() {
    let desk = desk().await;
    for number in 0..4 {
        let owner = person(&desk.world, &desk.auth, &format!("person{number}")).await;
        let key = TestKey::generate();
        let code = grant(&desk.auth, owner, &key).await;
        connect(&desk.auth, &key, &code).await.unwrap();
    }
    desk.taken("computer.changed").await;
    let off = password_off(&desk);
    let (a, b, c) = tokio::join!(sweep(&off), sweep(&off), sweep(&off));
    assert_eq!(a + b + c, 5);
    assert_eq!(desk.taken("computer.changed").await.len(), 5);
}

#[tokio::test]
async fn an_owner_whose_account_is_locked_holds_up_nobody_else() {
    let desk = desk().await;
    let second = person(&desk.world, &desk.auth, "second").await;
    let key = TestKey::generate();
    let code = grant(&desk.auth, second, &key).await;
    connect(&desk.auth, &key, &code).await.unwrap();
    desk.taken("computer.changed").await;
    let mut holder = desk.world.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM auth.user_account WHERE user_id = $1 FOR UPDATE")
        .bind(desk.owner.user_id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let off = password_off(&desk);
    let releasing = async {
        let mut ended = Vec::new();
        while ended.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
            ended = desk.taken("computer.changed").await;
        }
        holder.rollback().await.unwrap();
        ended
    };
    let releasing = tokio::time::timeout(Duration::from_secs(10), releasing);
    let (_, ended) = tokio::join!(sweep(&off), releasing);
    let ended = ended.expect("the other computer ends meanwhile");
    assert_eq!(ended[0]["user_id"], json!(second.user_id));
    let rest = desk.taken("computer.changed").await;
    assert_eq!(rest[0]["user_id"], json!(desk.owner.user_id));
}
